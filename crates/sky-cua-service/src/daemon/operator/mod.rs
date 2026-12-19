//! One interactive operator session for one shared window.
//!
//! Commands run through [`ServiceDaemon::run_sequence`], so the desktop lane
//! stays the only writer for MCP, JavaScript and this session. The design is
//! in `docs/features/operator-session.md`.
use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures_util::future::BoxFuture;
use sky_cua_platform::early_read;
use sky_cua_platform::local_control::{Interruption, LocalControl, OnInterrupt};
use sky_cua_platform::model::{
    AppShotCaptureFlags, AppShotEnvelope, MacEffectOutcome, MacOperation, MacSequenceEvidence,
    MacSequenceReceipt, MacSequenceStop as Stop, MacWindowTarget, ObservationReuse,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{OnceCell, mpsc, watch};
use tokio::time::Instant;

use super::observation::torn;
use super::sequence::SequenceWatch;
use super::*;
use crate::snapshot_manager::{Caller, DRAG_CALLER, caller};
#[cfg(test)]
use contract::Event;
use contract::{CloseReason, ControlMap, Intake, PauseReason, Plan, Press, Refusal};
use machine::{Admitted, Draft, Machine, Observation, Phase, ReadTicket, Scope, Stops};

pub(super) mod contract;
pub(super) mod machine;
pub(super) mod public;
#[cfg(test)]
pub(super) mod tests;

pub(in crate::daemon) use public::PublicOperatorManager;

/// Within the sequence executor's own limit.
const PRESS_DEADLINE_MS: u32 = 5_000;

struct Shared {
    machine: Mutex<Machine>,
    latest: watch::Sender<u64>,
    /// Weak handle to the active monitor owned by `run_operator`. Never keeps
    /// the event tap alive past `run_operator`'s exit.
    local_monitor: Mutex<Option<Weak<dyn LocalControl>>>,
}

/// Can only reduce authority. Holders never wait for the writer, a model or a
/// subscriber.
#[derive(Clone)]
pub(super) struct Control(Arc<Shared>);

/// The only way to grant or resume. Never hand it to a planner or its host
/// connection.
pub(super) struct Consent(Control);

/// Dropping the session stops it.
pub(super) struct Operator(Control);

/// Reads what a planner may see. It holds no authority, and sends nothing
/// anywhere.
#[cfg(test)]
pub(super) struct Planner(Control);

#[cfg(test)]
pub(super) struct Subscriber {
    control: Control,
    latest: watch::Receiver<u64>,
    seen: u64,
}

impl Control {
    fn with<T>(&self, act: impl FnOnce(&mut Machine) -> T) -> T {
        // A panic elsewhere must not disable the stop.
        let mut machine = self
            .0
            .machine
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let open = !machine.over();
        let phase = machine.phase();
        let result = act(&mut machine);
        let seq = machine.seq();
        // A close has no event until the drain, and the drain waits for it.
        // Command admission moves Ready -> Working without emitting an event.
        let closing = open && machine.over();
        let phase_changed = machine.phase() != phase;
        drop(machine);
        self.0.latest.send_if_modified(|latest| {
            let newer = *latest < seq;
            *latest = seq.max(*latest);
            newer || closing || phase_changed
        });
        result
    }

    pub(super) fn stop(&self) {
        self.with(|m| m.close(CloseReason::Requested));
    }

    pub(super) fn pause(&self, reason: PauseReason) {
        self.with(|m| m.pause(reason));
    }

    /// Runs on the monitor's thread, so no queue or task can delay it.
    fn interrupted(&self, why: Interruption) {
        match why {
            Interruption::Activity => self.pause(PauseReason::Activity),
            Interruption::Escape => self.with(|m| m.close(CloseReason::Escape)),
            Interruption::Lost => self.with(|m| m.close(CloseReason::MonitorLost)),
        }
    }

    #[cfg(test)]
    pub(super) fn revoke(&self, scope: Scope) {
        self.with(|m| m.revoke(scope));
    }

    /// The window that no other caller may write to. Reads the clock itself,
    /// so a session that nobody serves cannot keep it.
    fn reserved(&self) -> Option<MacWindowTarget> {
        let now = Instant::now();
        self.with(|m| {
            m.expire(now);
            m.grant(Scope::Mutation, now).map(|_| m.window().clone())
        })
    }

    /// Whether the session still holds the slot. Reads the clock itself,
    /// because nothing else notices an idle session that nobody serves.
    fn holds_slot(&self) -> bool {
        let now = Instant::now();
        self.with(|m| {
            m.expire(now);
            m.phase() != Phase::Closed
        })
    }

    /// From here on nothing can start. `closed` follows the native drain.
    pub(super) fn over(&self) -> bool {
        self.with(|m| m.over())
    }

    pub(super) fn closed(&self) -> bool {
        self.with(|m| m.phase() == Phase::Closed)
    }

    #[cfg(test)]
    pub(super) fn subscribe(&self) -> Subscriber {
        Subscriber {
            control: self.clone(),
            latest: self.0.latest.subscribe(),
            seen: 0,
        }
    }

    pub(super) fn subscribe_latest(&self) -> watch::Receiver<u64> {
        self.0.latest.subscribe()
    }

    pub(super) fn seq(&self) -> u64 {
        self.with(|m| m.seq())
    }

    pub(super) fn session_id(&self) -> String {
        self.with(|m| m.session().to_owned())
    }

    pub(super) fn touch(&self) {
        self.with(|m| m.touch_now(Instant::now()));
    }

    pub(super) fn local_mark_and_idle(&self) -> Option<(u64, bool)> {
        let weak = self
            .0
            .local_monitor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        let local = weak.upgrade()?;
        Some((local.mark(), local.input_idle()))
    }
}

impl Consent {
    pub(super) fn authorize(&self, scope: Scope, ttl: Duration) {
        self.0.with(|m| m.authorize(scope, ttl, Instant::now()));
        // A renewal has no event, but it moves the next deadline.
        self.0.0.latest.send_modify(|_| ());
    }

    pub(super) fn resume(&self) -> Result<(), Refusal> {
        self.0.with(|m| m.resume(Instant::now()))
    }
}

impl Operator {
    pub(super) fn control(&self) -> Control {
        self.0.clone()
    }

    #[cfg(test)]
    pub(super) fn planner(&self) -> Planner {
        Planner(self.control())
    }
}

#[cfg(test)]
impl Planner {
    /// The controls of the snapshot that the last `planning` or `ready` event
    /// named. `None` once a command, a pause or newer state has replaced it.
    pub(super) fn controls(&self, snapshot_id: &str) -> Option<Arc<ControlMap>> {
        self.0.with(|m| m.controls(snapshot_id))
    }
}

impl Drop for Operator {
    fn drop(&mut self) {
        self.0.with(|m| m.close(CloseReason::Disconnected));
    }
}

#[cfg(test)]
impl Subscriber {
    /// Waits for events. The count says how many this reader missed. A reader
    /// that falls behind loses the oldest events and delays nobody.
    pub(super) async fn next(&mut self) -> (u64, Vec<Event>) {
        let seen = self.seen;
        drop(self.latest.wait_for(|latest| *latest > seen).await);
        let (missed, events) = self.control.with(|m| m.events_since(seen));
        self.seen = events.last().map_or(seen, |event| event.seq);
        (missed, events)
    }
}

/// Keeps the slot for a server until all its native work has ended. Declare it
/// before anything that does such work, so it is dropped last.
struct Served(Control);

impl Served {
    fn new(control: Control) -> Self {
        control.with(Machine::serve);
        Self(control)
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        self.0.with(Machine::unserve);
    }
}

/// An admitted command. Losing it counts as a possible write.
struct Job {
    control: Control,
    admitted: Admitted,
    progress: mpsc::Sender<MacSequenceEvidence>,
    steps: mpsc::Receiver<MacSequenceEvidence>,
}

impl Job {
    fn new(control: &Control, admitted: Admitted) -> Self {
        let (progress, steps) = mpsc::channel(admitted.plan.steps().len());
        Self {
            control: control.clone(),
            admitted,
            progress,
            steps,
        }
    }

    fn finish(&mut self, receipt: Option<MacSequenceReceipt>) {
        let command = self.admitted.command;
        // The writer sends each proof before it starts the next step.
        while let Ok(step) = self.steps.try_recv() {
            self.control.with(|m| m.step(command, step));
        }
        self.control
            .with(|m| m.finish(command, receipt, Instant::now()));
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // Does nothing after a normal finish.
        self.finish(None);
    }
}

/// Armed by the first read, which needs a mutation grant.
type Local = OnceCell<Arc<dyn LocalControl>>;

async fn drive<T>(task: &mut Option<BoxFuture<'_, T>>) -> T {
    match task {
        Some(task) => task.await,
        None => std::future::pending().await,
    }
}

impl ServiceDaemon {
    /// Claims the only session slot. It stays claimed through pauses and until
    /// every read and command has drained.
    #[cfg(test)]
    pub(super) fn begin_operator(
        &self,
        window: MacWindowTarget,
    ) -> Result<(Operator, Consent), Refusal> {
        let owner = caller().ok_or(Refusal::NotOwner)?;
        self.begin_operator_with_owner(window, owner)
    }

    pub(super) fn begin_operator_with_owner(
        &self,
        window: MacWindowTarget,
        owner: Caller,
    ) -> Result<(Operator, Consent), Refusal> {
        if !self.backend.supports_mac_cua() {
            return Err(Refusal::Unsupported);
        }
        let mut slot = self.operator.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(Control::holds_slot) {
            return Err(Refusal::Busy);
        }
        let session = uuid::Uuid::new_v4().to_string();
        let machine = Machine::begin(session, owner, window, Instant::now());
        let control = Control(Arc::new(Shared {
            latest: watch::Sender::new(machine.seq()),
            machine: Mutex::new(machine),
            local_monitor: Mutex::new(None),
        }));
        *slot = Some(control.clone());
        Ok((Operator(control.clone()), Consent(control)))
    }

    /// True until every read and press of the session has drained, even after
    /// its transport has gone. The daemon must not exit before that.
    pub(crate) fn has_operator(&self) -> bool {
        let slot = self.operator.lock().unwrap_or_else(PoisonError::into_inner);
        slot.as_ref().is_some_and(Control::holds_slot)
    }

    pub(super) fn reserved_window(&self) -> Option<MacWindowTarget> {
        let slot = self.operator.lock().unwrap_or_else(PoisonError::into_inner);
        slot.as_ref().and_then(Control::reserved)
    }

    #[cfg(test)]
    pub(super) fn reserve_window_for_test(&self, window_id: &str) {
        let now = Instant::now();
        let mut machine = Machine::begin(
            "test-reserved-session".to_string(),
            (1, 1),
            MacWindowTarget {
                pid: 999,
                window_id: window_id.to_string(),
            },
            now,
        );
        machine.authorize(Scope::Mutation, Duration::from_secs(60), now);
        let control = Control(Arc::new(Shared {
            latest: watch::Sender::new(machine.seq()),
            machine: Mutex::new(machine),
            local_monitor: Mutex::new(None),
        }));
        let mut slot = self.operator.lock().unwrap_or_else(PoisonError::into_inner);
        *slot = Some(control);
    }

    /// Call with the desktop lane held, before any write that the session did
    /// not admit itself. A write to an unknown window might reach the shared
    /// one, so it is refused too.
    pub(super) fn check_reserved(&self, window_id: Option<&str>) -> Result<(), BackendError> {
        match self.reserved_window() {
            Some(shared) if window_id.is_none_or(|id| id == shared.window_id) => {
                Err(BackendError::new(
                    BackendErrorCode::WindowInOperatorSession,
                    "this window is in an operator session; wait for it to end or stop it",
                ))
            }
            _ => Ok(()),
        }
    }

    /// Returns once the session has closed and every read and write has drained.
    ///
    /// The work runs in its own task. A transport that drops this future only
    /// closes the session: the slot and the desktop lane stay taken until
    /// native work has ended.
    pub(super) async fn serve_operator(
        self: &Arc<Self>,
        operator: Operator,
        input: impl AsyncRead + Send + Unpin + 'static,
    ) {
        let Some(owner) = caller() else {
            return;
        };
        let served = Served::new(operator.control());
        let daemon = self.clone();
        let task = async move { daemon.run_operator(&served, owner, input).await };
        let task = tokio::spawn(DRAG_CALLER.scope(Some(owner), task));
        if let Err(error) = task.await {
            tracing::error!(%error, "operator session failed");
        }
        drop(operator);
    }

    async fn run_operator(
        &self,
        Served(control): &Served,
        owner: Caller,
        mut input: impl AsyncRead + Unpin,
    ) {
        let mut latest = control.0.latest.subscribe();
        let mut intake = Intake::default();
        let mut bytes = [0; 4096];
        let local = Local::new();
        let mut read: Option<BoxFuture<'_, ()>> = None;
        let mut work: Option<BoxFuture<'_, ()>> = None;
        loop {
            let wake = control.with(|m| m.expire(Instant::now()));
            let over = drop_input_if_over(control, &mut intake);
            if over && read.is_none() && work.is_none() {
                return;
            }
            // A cancelled read still has to drain before the next one.
            if read.is_none()
                && let Some(ticket) = control.with(Machine::begin_read)
            {
                read = Some(Box::pin(self.read_for_operator(control, ticket, &local)));
            }

            // Fair on purpose. Constant input must not starve cleanup.
            tokio::select! {
                count = input.read(&mut bytes), if !over => match count {
                    Ok(count) if count > 0 => {
                        intake.extend(&bytes[..count]);
                        if let Some(job) = receive(control, &mut intake, owner) {
                            work = Some(Box::pin(self.run_for_operator(job)));
                        }
                    }
                    _ => control.with(|m| m.close(CloseReason::Disconnected)),
                },
                () = drive(&mut read) => read = None,
                () = drive(&mut work) => work = None,
                _ = latest.changed() => {}
                () = tokio::time::sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {}
            }
        }
    }

    async fn read_for_operator(&self, control: &Control, ticket: ReadTicket, local: &Local) {
        let observation = self.observe_for_operator(control, &ticket, local).await;
        control.with(|m| m.observed(ticket.number, observation));
    }

    async fn observe_for_operator(
        &self,
        control: &Control,
        ticket: &ReadTicket,
        local: &Local,
    ) -> Result<Observation, PauseReason> {
        let arm = || async {
            let on_interrupt_control = control.clone();
            let interrupted: OnInterrupt =
                Arc::new(move |why| on_interrupt_control.interrupted(why));
            let boxed = self.backend.arm_local_control(interrupted).await?;
            let arc: Arc<dyn LocalControl> = Arc::from(boxed);
            *control
                .0
                .local_monitor
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Arc::downgrade(&arc));
            Ok::<_, Interruption>(arc)
        };
        let local = local.get_or_try_init(arm).await.map_err(|why| match why {
            Interruption::Activity => PauseReason::Activity,
            Interruption::Lost => PauseReason::Unmonitored,
            Interruption::Escape => {
                control.interrupted(why);
                PauseReason::Activity
            }
        })?;
        let mark = local.mark();

        let context = CuaRequestContext {
            session_id: ticket.session.clone(),
            turn_id: format!("read-{}", ticket.number),
            appshot_id: None,
            deadline_ms: None,
        };
        let capture = self.capture_mac_appshot(
            context,
            format!("operator-{}", ticket.number),
            Some(ticket.window.clone()),
            false,
            AppShotCaptureFlags {
                include_ax_text: true,
            },
            ticket.cancel.clone(),
        );
        let listener = Arc::new({
            let (control, number) = (control.clone(), ticket.number);
            move |tree: early_read::EarlyTree<'_>| {
                let draft = Draft {
                    snapshot_id: tree.snapshot_id.to_owned(),
                    bounds: tree.window_bounds.cloned(),
                    controls: Arc::new(ControlMap::new(tree.window_title, tree.elements)),
                };
                control.with(|m| m.drafted(number, draft));
            }
        });
        let shot = match early_read::scope(listener, capture).await {
            ServiceResponse::AppShotCapture { result } => result.appshot,
            _ => None,
        };
        let observation = match shot {
            Some(shot) => self.operator_observation(&shot).await,
            None => None,
        };
        let observation = observation.ok_or(PauseReason::ObservationFailed)?;
        // A read that was interrupted must not arm the monitor again.
        if !control.with(|m| m.is_reading(ticket.number)) || !local.ready(mark) {
            return Err(PauseReason::Activity);
        }
        Ok(observation)
    }

    async fn operator_observation(&self, shot: &AppShotEnvelope) -> Option<Observation> {
        let snapshot_id = &shot.action_snapshot.snapshot_id;
        let (bounds, controls) = {
            let snapshots = self.snapshots.lock().await;
            let snapshot = snapshots.get(snapshot_id)?;
            let app = snapshot.focused_app.as_ref();
            let title = app.and_then(|app| app.window_title.as_deref());
            let capture = snapshot.capture.as_ref()?;
            let bounds = capture.source_logical_rect.as_ref();
            (
                bounds.or(capture.logical_rect.as_ref()).cloned(),
                ControlMap::new(title, &snapshot.elements),
            )
        };
        let status = shot.observation.as_ref();
        Some(Observation {
            appshot_id: shot.appshot_id.clone(),
            snapshot_id: snapshot_id.clone(),
            actionable: shot.coverage.semantics_complete
                && !shot.coverage.projection_truncated
                && status.is_none_or(|status| status.reuse == ObservationReuse::Revalidate),
            changed: status.is_some_and(|status| torn(&status.causes).is_some()),
            bounds,
            controls: Arc::new(controls),
        })
    }

    async fn run_for_operator(&self, mut job: Job) {
        let receipt = {
            let Job {
                control,
                admitted,
                progress,
                steps,
            } = &mut job;
            let work = self.execute_for_operator(admitted, progress);
            tokio::pin!(work);
            loop {
                tokio::select! {
                    biased;
                    Some(step) = steps.recv() => control.with(|m| m.step(admitted.command, step)),
                    receipt = &mut work => break receipt,
                }
            }
        };
        job.finish(Some(receipt));
    }

    async fn execute_for_operator(
        &self,
        admitted: &Admitted,
        progress: &mpsc::Sender<MacSequenceEvidence>,
    ) -> MacSequenceReceipt {
        let mut context = CuaRequestContext {
            session_id: admitted.session.clone(),
            turn_id: format!("command-{}", admitted.command),
            appshot_id: Some(admitted.appshot_id.clone()),
            deadline_ms: None,
        };
        let plan = match &admitted.plan {
            Plan::Sequence(plan) => plan,
            Plan::Press(press) => {
                context.deadline_ms = Some(PRESS_DEADLINE_MS);
                return self
                    .press_for_operator(context, press, &admitted.stop, progress)
                    .await;
            }
        };
        let watch = SequenceWatch {
            progress,
            superseded: &admitted.stop.between_steps,
        };
        let stop = admitted.stop.now.clone();
        match self.run_sequence(context, plan, stop, Some(watch)).await {
            ServiceResponse::MacSequence { receipt, .. } => receipt,
            // Any other reply comes from before the first dispatch.
            _ => MacSequenceReceipt {
                stop: Stop::Refused,
                verified: vec![],
                last_possible_write: None,
                skipped: plan.steps.iter().map(|step| step.id).collect(),
                revision: None,
            },
        }
    }

    /// Reports the existing checked press as a one-step sequence.
    async fn press_for_operator(
        &self,
        context: CuaRequestContext,
        press: &Press,
        stops: &Stops,
        progress: &mpsc::Sender<MacSequenceEvidence>,
    ) -> MacSequenceReceipt {
        let action = PendingAction::Window {
            background_only: false,
            window: press.window.clone(),
            snapshot_id: press.snapshot_id.clone(),
            operation: MacOperation::Press {
                element_index: press.step.element_index,
            },
            effect: Some(press.step.effect.clone()),
            post_action_sleep_ms: 0,
        };
        let started = Instant::now();
        let superseded = &stops.between_steps;
        let reply = self
            .run_cua_action(context, action, stops.now.clone(), Some(superseded))
            .await;

        let id = press.step.id;
        let mut verified = vec![];
        let stop = match reply {
            ServiceResponse::MacAction {
                effect: Some(effect),
                ..
            } if effect.outcome == MacEffectOutcome::Verified => {
                let evidence = MacSequenceEvidence {
                    id,
                    elapsed_us: started.elapsed().as_micros() as u64,
                    effect,
                };
                // Holds every step of the plan, so it always has room.
                let _ = progress.try_send(evidence.clone());
                verified.push(evidence);
                Stop::Complete
            }
            ServiceResponse::Error { code, .. } => match code.as_str() {
                "SKY_CUA_ACTION_OUTCOME_UNKNOWN" => Stop::Unknown,
                "SKY_CUA_DEADLINE_EXCEEDED" => Stop::Deadline,
                "SKY_CUA_TURN_CANCELLED" => Stop::Cancelled,
                _ if superseded.is_cancelled() => Stop::Cancelled,
                _ => Stop::Refused,
            },
            // The press went out without a proof.
            _ => Stop::Unknown,
        };
        let wrote = matches!(stop, Stop::Complete | Stop::Unknown);
        MacSequenceReceipt {
            stop,
            last_possible_write: wrote.then_some(id),
            skipped: (!wrote).then_some(id).into_iter().collect(),
            revision: verified.first().map(|step| step.effect.revision),
            verified,
        }
    }
}

fn drop_input_if_over(control: &Control, intake: &mut Intake) -> bool {
    let over = control.over();
    if over {
        *intake = Intake::default();
    }
    over
}

/// Applies every complete message until one ends the session. At most one
/// command can be admitted, because admission uses up the observation.
fn receive(control: &Control, intake: &mut Intake, owner: Caller) -> Option<Job> {
    let mut job = None;
    while !control.over()
        && let Some(message) = intake.take()
    {
        let Ok(message) = message else {
            control.with(|m| m.close(CloseReason::Malformed));
            break;
        };
        if let Some(admitted) = control.with(|m| m.receive(owner, message, Instant::now())) {
            job = Some(Job::new(control, admitted));
        }
    }
    job
}
