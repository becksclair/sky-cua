//! One interactive operator session for one shared window.
//!
//! Commands run through [`ServiceDaemon::run_sequence`], so the desktop lane
//! stays the only writer for MCP, JavaScript and this session. The design is
//! in `docs/features/operator-session.md`.
use std::sync::{Arc, Mutex, PoisonError};

use futures_util::future::BoxFuture;
use sky_cua_platform::model::{
    AppShotCaptureFlags, MacSequenceEvidence, MacSequenceReceipt, MacSequenceStop, MacWindowTarget,
    ObservationReuse,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::sequence::SequenceWatch;
use super::*;
use crate::snapshot_manager::{Caller, caller};
use contract::{CloseReason, Event, Intake, PauseReason, Refusal};
use machine::{Admitted, Machine, Observation, Phase, ReadTicket, Scope};

pub(super) mod contract;
pub(super) mod machine;
#[cfg(test)]
pub(super) mod tests;

struct Shared {
    machine: Mutex<Machine>,
    latest: watch::Sender<u64>,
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
        let result = act(&mut machine);
        let seq = machine.seq();
        drop(machine);
        self.0.latest.send_if_modified(|latest| {
            let newer = *latest < seq;
            *latest = seq.max(*latest);
            newer
        });
        result
    }

    pub(super) fn stop(&self) {
        self.with(|m| m.close(CloseReason::Requested));
    }

    pub(super) fn pause(&self, reason: PauseReason) {
        self.with(|m| m.pause(reason));
    }

    pub(super) fn revoke(&self, scope: Scope) {
        self.with(|m| m.revoke(scope));
    }

    pub(super) fn closed(&self) -> bool {
        self.with(|m| m.phase() == Phase::Closed)
    }

    pub(super) fn subscribe(&self) -> Subscriber {
        Subscriber {
            control: self.clone(),
            latest: self.0.latest.subscribe(),
            seen: 0,
        }
    }
}

impl Consent {
    pub(super) fn authorize(&self, scope: Scope, ttl: Duration) {
        self.0.with(|m| m.authorize(scope, ttl, Instant::now()));
    }

    pub(super) fn resume(&self) -> Result<(), Refusal> {
        self.0.with(|m| m.resume(Instant::now()))
    }
}

impl Operator {
    pub(super) fn control(&self) -> Control {
        self.0.clone()
    }
}

impl Drop for Operator {
    fn drop(&mut self) {
        self.0.with(|m| m.close(CloseReason::Disconnected));
    }
}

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

/// An admitted command. Losing it counts as a possible write.
struct Job {
    control: Control,
    admitted: Admitted,
    progress: mpsc::Sender<MacSequenceEvidence>,
    steps: mpsc::Receiver<MacSequenceEvidence>,
}

impl Job {
    fn new(control: &Control, admitted: Admitted) -> Self {
        let (progress, steps) = mpsc::channel(admitted.plan.steps.len());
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

async fn drive(task: &mut Option<BoxFuture<'_, ()>>) {
    match task {
        Some(task) => task.await,
        None => std::future::pending().await,
    }
}

impl ServiceDaemon {
    /// Claims the only session slot. It stays claimed through pauses and until
    /// the last command has drained.
    pub(super) fn begin_operator(
        &self,
        window: MacWindowTarget,
    ) -> Result<(Operator, Consent), Refusal> {
        if !self.backend.supports_mac_cua() {
            return Err(Refusal::Unsupported);
        }
        let owner = caller().ok_or(Refusal::NotOwner)?;
        let mut slot = self.operator.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|current| !current.closed()) {
            return Err(Refusal::Busy);
        }
        let session = uuid::Uuid::new_v4().to_string();
        let machine = Machine::begin(session, owner, window, Instant::now());
        let control = Control(Arc::new(Shared {
            latest: watch::Sender::new(machine.seq()),
            machine: Mutex::new(machine),
        }));
        *slot = Some(control.clone());
        Ok((Operator(control.clone()), Consent(control)))
    }

    /// Runs until the session has closed and every read and write has drained.
    pub(super) async fn serve_operator(
        &self,
        operator: Operator,
        mut input: impl AsyncRead + Unpin,
    ) {
        let control = operator.control();
        let Some(owner) = caller() else {
            return;
        };
        let mut latest = control.0.latest.subscribe();
        let mut intake = Intake::default();
        let mut bytes = [0; 4096];
        let mut open = true;
        let mut read: Option<BoxFuture<'_, ()>> = None;
        let mut work: Option<BoxFuture<'_, ()>> = None;
        loop {
            let wake = control.with(|m| m.expire(Instant::now()));
            // A cancelled read still has to drain before the next one.
            if read.is_none() {
                if control.closed() {
                    return;
                }
                if let Some(ticket) = control.with(Machine::begin_read) {
                    read = Some(Box::pin(self.read_for_operator(control.clone(), ticket)));
                }
            }

            // Fair on purpose. Constant input must not starve cleanup.
            tokio::select! {
                count = input.read(&mut bytes), if open => match count {
                    Ok(count) if count > 0 => {
                        intake.extend(&bytes[..count]);
                        if let Some(job) = receive(&control, &mut intake, owner) {
                            work = Some(Box::pin(self.run_for_operator(job)));
                        }
                    }
                    _ => {
                        open = false;
                        control.with(|m| m.close(CloseReason::Disconnected));
                    }
                },
                () = drive(&mut read) => read = None,
                () = drive(&mut work) => work = None,
                _ = latest.changed() => {}
                () = tokio::time::sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {}
            }
        }
    }

    async fn read_for_operator(&self, control: Control, ticket: ReadTicket) {
        let context = CuaRequestContext {
            session_id: ticket.session.clone(),
            turn_id: format!("read-{}", ticket.number),
            appshot_id: None,
            deadline_ms: None,
        };
        let reply = self
            .capture_mac_appshot(
                context,
                format!("operator-{}", ticket.number),
                Some(ticket.window.clone()),
                false,
                AppShotCaptureFlags {
                    include_ax_text: true,
                },
                ticket.cancel.clone(),
            )
            .await;
        let shot = match reply {
            ServiceResponse::AppShotCapture { result } => result.appshot,
            _ => None,
        };
        let observation = shot.map(|shot| Observation {
            actionable: shot.coverage.semantics_complete
                && !shot.coverage.projection_truncated
                && shot
                    .observation
                    .as_ref()
                    .is_none_or(|status| status.reuse == ObservationReuse::Revalidate),
            appshot_id: shot.appshot_id.clone(),
            snapshot_id: shot.action_snapshot.snapshot_id.clone(),
        });
        control.with(|m| m.observed(&ticket, observation));
    }

    async fn run_for_operator(&self, mut job: Job) {
        let response = {
            let Job {
                control,
                admitted,
                progress,
                steps,
            } = &mut job;
            let context = CuaRequestContext {
                session_id: admitted.session.clone(),
                turn_id: format!("command-{}", admitted.command),
                appshot_id: Some(admitted.appshot_id.clone()),
                deadline_ms: None,
            };
            let watch = SequenceWatch {
                progress,
                superseded: &admitted.stop.between_steps,
            };
            let stop = admitted.stop.now.clone();
            let work = self.run_sequence(context, &admitted.plan, stop, Some(watch));
            tokio::pin!(work);
            loop {
                tokio::select! {
                    biased;
                    Some(step) = steps.recv() => control.with(|m| m.step(admitted.command, step)),
                    response = &mut work => break response,
                }
            }
        };
        let receipt = match response {
            ServiceResponse::MacSequence { receipt, .. } => receipt,
            // Any other reply comes from before the first dispatch.
            _ => MacSequenceReceipt {
                stop: MacSequenceStop::Refused,
                verified: vec![],
                last_possible_write: None,
                skipped: job.admitted.plan.steps.iter().map(|s| s.id).collect(),
                revision: None,
            },
        };
        job.finish(Some(receipt));
    }
}

/// Applies every complete message. At most one command can be admitted,
/// because admission uses up the observation.
fn receive(control: &Control, intake: &mut Intake, owner: Caller) -> Option<Job> {
    let mut job = None;
    while let Some(message) = intake.take() {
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
