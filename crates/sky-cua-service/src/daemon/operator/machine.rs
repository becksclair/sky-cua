//! Session state without I/O. Every method returns at once, so a stop waits
//! for no model, desktop, subscriber or cleanup work.
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use sky_cua_platform::model::{
    CuaCancellation, MacSequenceEvidence, MacSequenceReceipt, MacSequenceStop as Stop,
    MacWindowTarget, OperatorSessionPhase, RectF,
};
use tokio::time::Instant;

use super::contract::{
    Basis, Body, CancelReason, Cause, CloseReason, Command, ControlMap, Event, Kind, Message,
    PauseReason, Plan, Refusal, VERSION,
};
use crate::snapshot_manager::Caller;

pub const JOURNAL: usize = 64;
pub const IDLE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// No mutation authority.
    Stopped,
    Observing,
    Ready,
    Working,
    /// Only explicit consent resumes.
    Paused,
    /// Waits for native cleanup.
    Closing(CloseReason),
    Closed,
}

/// Granted and revoked separately. None implies another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Preview,
    Mutation,
    Guidance,
}

struct Grant {
    generation: u64,
    expires: Instant,
}

struct Running {
    command: u64,
    steps: Vec<u16>,
    verified: usize,
    superseded: bool,
    stop: Stops,
}

#[derive(Clone, Default)]
pub struct Stops {
    /// Stops as soon as the native step allows. A press in flight may end
    /// without proof.
    pub now: CuaCancellation,
    /// Lets the current step finish and prove its effect, then stops.
    pub between_steps: CuaCancellation,
}

pub struct Observation {
    pub appshot_id: String,
    pub snapshot_id: String,
    pub actionable: bool,
    /// The window's content was seen to change during the read.
    pub changed: bool,
    /// Where the window was, in desktop points.
    pub bounds: Option<RectF>,
    pub controls: Arc<ControlMap>,
}

/// The Accessibility part of a read that has not finished. It supports
/// planning and no command.
pub struct Draft {
    pub snapshot_id: String,
    pub bounds: Option<RectF>,
    pub controls: Arc<ControlMap>,
}

pub struct ReadTicket {
    pub number: u64,
    pub session: String,
    pub window: MacWindowTarget,
    pub cancel: CuaCancellation,
}

pub struct Admitted {
    pub command: u64,
    pub session: String,
    pub appshot_id: String,
    pub plan: Plan,
    pub stop: Stops,
}

pub struct Machine {
    session: String,
    owner: Caller,
    window: MacWindowTarget,
    phase: Phase,
    basis: Basis,
    grants: [Option<Grant>; 3],
    generation: u64,
    observation: Option<Observation>,
    early_read_holds: Option<bool>,
    reading: Option<(u64, CuaCancellation)>,
    draft: Option<Draft>,
    reads: u64,
    running: Option<Running>,
    /// A server may still have a read, a press or the monitor open.
    served: bool,
    last_command: u64,
    pre_cancelled: VecDeque<u64>,
    idle_at: Instant,
    journal: VecDeque<Event>,
    seq: u64,
}

impl Machine {
    pub fn begin(session: String, owner: Caller, window: MacWindowTarget, now: Instant) -> Self {
        let mut machine = Self {
            session,
            owner,
            window: window.clone(),
            phase: Phase::Stopped,
            basis: Basis::default(),
            grants: [const { None }; 3],
            generation: 0,
            observation: None,
            early_read_holds: None,
            reading: None,
            draft: None,
            reads: 0,
            running: None,
            served: false,
            last_command: 0,
            pre_cancelled: VecDeque::new(),
            idle_at: now + IDLE,
            journal: VecDeque::with_capacity(JOURNAL),
            seq: 0,
        };
        machine.emit(Kind::Begin { window });
        machine
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn phase_wire(&self) -> OperatorSessionPhase {
        match self.phase {
            Phase::Stopped => OperatorSessionPhase::Stopped,
            Phase::Observing => OperatorSessionPhase::Observing,
            Phase::Ready => OperatorSessionPhase::Ready,
            Phase::Working => OperatorSessionPhase::Working,
            Phase::Paused => OperatorSessionPhase::Paused,
            Phase::Closing(_) => OperatorSessionPhase::Closing,
            Phase::Closed => OperatorSessionPhase::Closed,
        }
    }

    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn basis(&self) -> Basis {
        self.basis
    }

    pub fn window(&self) -> &MacWindowTarget {
        &self.window
    }

    pub fn running_command(&self) -> Option<u64> {
        self.running.as_ref().map(|run| run.command)
    }

    pub fn current_observation_meta(&self) -> (Option<String>, Option<String>, Option<bool>) {
        if let Some(observation) = &self.observation {
            return (
                Some(observation.snapshot_id.clone()),
                Some(observation.appshot_id.clone()),
                self.early_read_holds,
            );
        }
        if let Some(draft) = &self.draft {
            return (Some(draft.snapshot_id.clone()), None, None);
        }
        (None, None, None)
    }

    pub fn current_controls(&self) -> Option<Arc<ControlMap>> {
        self.observation
            .as_ref()
            .map(|o| o.controls.clone())
            .or_else(|| self.draft.as_ref().map(|d| d.controls.clone()))
    }

    pub fn touch_now(&mut self, now: Instant) {
        if !self.over() {
            self.touch(now);
        }
    }

    /// Nothing may start any more. Native work may still have to drain.
    pub fn over(&self) -> bool {
        matches!(self.phase, Phase::Closing(_) | Phase::Closed)
    }

    /// Keeps the session from closing for good until `unserve`.
    pub fn serve(&mut self) {
        self.served = true;
    }

    pub fn unserve(&mut self) {
        self.served = false;
        self.settle();
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Events after `seen`, and how many of those the journal already dropped.
    pub fn events_since(&self, seen: u64) -> (u64, Vec<Event>) {
        let oldest = self.journal.front().map_or(0, |event| event.seq);
        let events = self.journal.iter().filter(|event| event.seq > seen);
        (oldest.saturating_sub(seen + 1), events.cloned().collect())
    }

    /// The live generation of a grant. Output from an older one is void.
    pub fn grant(&self, scope: Scope, now: Instant) -> Option<u64> {
        self.grants[scope as usize]
            .as_ref()
            .filter(|grant| !self.over() && now < grant.expires)
            .map(|grant| grant.generation)
    }

    pub fn authorize(&mut self, scope: Scope, ttl: Duration, now: Instant) {
        if self.over() {
            return;
        }
        self.generation += 1;
        self.grants[scope as usize] = Some(Grant {
            generation: self.generation,
            expires: now + ttl,
        });
        self.touch(now);
        if scope == Scope::Mutation && self.phase == Phase::Stopped {
            self.basis.control += 1;
            self.phase = Phase::Observing;
            self.revision(Cause::Authorized);
        }
    }

    #[cfg(test)]
    pub fn revoke(&mut self, scope: Scope) {
        self.withdraw(scope, Cause::Revoked);
    }

    fn withdraw(&mut self, scope: Scope, cause: Cause) {
        let held = self.grants[scope as usize].take().is_some();
        if !held || scope != Scope::Mutation || self.over() {
            return;
        }
        self.invalidate();
        // New authority never lifts a pause.
        if self.phase != Phase::Paused {
            self.phase = Phase::Stopped;
        }
        self.revision(cause);
    }

    pub fn resume(&mut self, now: Instant) -> Result<(), Refusal> {
        if self.phase != Phase::Paused {
            return Err(Refusal::NotReady);
        }
        if self.running.is_some() {
            return Err(Refusal::Busy);
        }
        if self.grant(Scope::Mutation, now).is_none() {
            return Err(Refusal::NoGrant);
        }
        self.basis.control += 1;
        self.phase = Phase::Observing;
        self.touch(now);
        self.revision(Cause::Resumed);
        Ok(())
    }

    pub fn pause(&mut self, reason: PauseReason) {
        if self.over() || self.phase == Phase::Stopped {
            return;
        }
        self.invalidate();
        if self.phase != Phase::Paused {
            self.phase = Phase::Paused;
            self.emit(Kind::Paused { reason });
        }
    }

    pub fn close(&mut self, reason: CloseReason) {
        if self.over() {
            return;
        }
        self.invalidate();
        self.phase = Phase::Closing(reason);
        self.settle();
    }

    /// Applies expired limits and returns the next one.
    pub fn expire(&mut self, now: Instant) -> Option<Instant> {
        if !self.over() && self.running.is_none() && now >= self.idle_at {
            self.close(CloseReason::Idle);
        }
        for scope in [Scope::Preview, Scope::Guidance, Scope::Mutation] {
            let grant = &self.grants[scope as usize];
            if grant.as_ref().is_some_and(|grant| now >= grant.expires) {
                self.withdraw(scope, Cause::Expired);
            }
        }
        if self.over() {
            return None;
        }
        let idle = self.running.is_none().then_some(self.idle_at);
        let grants = self.grants.iter().flatten().map(|grant| grant.expires);
        grants.chain(idle).min()
    }

    /// Returns a command to run. Only an admitted command may reach the writer.
    pub fn receive(&mut self, owner: Caller, message: Message, now: Instant) -> Option<Admitted> {
        if owner != self.owner || message.session != self.session {
            self.close(CloseReason::Foreign);
            return None;
        }
        self.touch(now);
        match message.body {
            Body::Propose { command } => return self.admit(*command, now).ok(),
            Body::Revise {} => self.revise(),
            Body::Cancel { command } => {
                if let Some(run) = self.running.as_ref().filter(|run| run.command == command) {
                    run.stop.between_steps.cancel();
                }
            }
            Body::Pause {} => self.pause(PauseReason::Requested),
            Body::Stop {} => self.close(CloseReason::Requested),
        }
        None
    }

    pub fn revise_intent(&mut self, now: Instant) {
        if self.over() {
            return;
        }
        self.touch(now);
        self.revise();
    }

    pub fn cancel_command(&mut self, command: u64, now: Instant) {
        if self.over() {
            return;
        }
        self.touch(now);
        if let Some(run) = self.running.as_ref().filter(|run| run.command == command) {
            run.stop.between_steps.cancel();
        }
    }

    /// Cancels `command` if running, or records it so an unread `Body::Propose`
    /// already queued in the internal pipe cannot execute when later drained.
    pub fn cancel_queued_or_running(&mut self, command: u64, now: Instant) {
        if self.over() {
            return;
        }
        self.touch(now);
        if let Some(run) = self.running.as_ref().filter(|run| run.command == command) {
            run.stop.between_steps.cancel();
        } else if command > self.last_command && !self.pre_cancelled.contains(&command) {
            if self.pre_cancelled.len() == JOURNAL {
                self.pre_cancelled.pop_front();
            }
            self.pre_cancelled.push_back(command);
        }
    }

    fn revise(&mut self) {
        if self.over() {
            return;
        }
        self.basis.intent += 1;
        if let Some(run) = &mut self.running {
            run.superseded = true;
            run.stop.between_steps.cancel();
        }
        // The observation still holds, so a new plan needs no new read.
        self.revision(Cause::Intent);
    }

    /// The only way to a running command.
    pub fn admit(&mut self, command: Command, now: Instant) -> Result<Admitted, Refusal> {
        if let Some(pos) = self.pre_cancelled.iter().position(|&id| id == command.id) {
            self.pre_cancelled.remove(pos);
            self.last_command = self.last_command.max(command.id);
            if !self.over() {
                self.emit(Kind::Cancelled {
                    command: command.id,
                    reason: CancelReason::Requested,
                    verified: vec![],
                    skipped: command.plan.steps().iter().map(|step| step.id).collect(),
                });
            }
            return Err(Refusal::Stale);
        }
        let repeated = command.id <= self.last_command;
        self.last_command = self.last_command.max(command.id);
        let checked = if repeated {
            Err(Refusal::Duplicate)
        } else {
            self.check(&command, now)
        };
        // An observation supports one command.
        let observation = checked.and_then(|()| self.observation.take().ok_or(Refusal::NotReady));
        let observation = match observation {
            Ok(observation) => {
                self.early_read_holds = None;
                observation
            }
            Err(reason) => {
                if !self.over() {
                    self.emit(Kind::Refused {
                        command: command.id,
                        reason,
                    });
                }
                return Err(reason);
            }
        };

        let stop = Stops::default();
        self.phase = Phase::Working;
        self.running = Some(Running {
            command: command.id,
            steps: command.plan.steps().iter().map(|step| step.id).collect(),
            verified: 0,
            superseded: false,
            stop: stop.clone(),
        });
        Ok(Admitted {
            command: command.id,
            session: self.session.clone(),
            appshot_id: observation.appshot_id,
            plan: command.plan,
            stop,
        })
    }

    fn check(&self, command: &Command, now: Instant) -> Result<(), Refusal> {
        let current = match (self.phase, &self.observation) {
            (Phase::Ready, Some(observation)) => &observation.snapshot_id,
            _ if self.running.is_some() => return Err(Refusal::Busy),
            _ => return Err(Refusal::NotReady),
        };
        if command.basis != self.basis {
            return Err(Refusal::Stale);
        }
        if self.grant(Scope::Mutation, now).is_none() {
            return Err(Refusal::NoGrant);
        }
        if command.plan.window() != &self.window || command.plan.snapshot_id() != current {
            return Err(Refusal::OutOfScope);
        }
        command.plan.validate().map_err(|_| Refusal::Invalid)
    }

    /// What a planner may see of the current observation, finished or not.
    #[cfg(test)]
    pub fn controls(&self, snapshot_id: &str) -> Option<Arc<ControlMap>> {
        let observation = self.observation.as_ref();
        let observed = observation.map(|o| (&o.snapshot_id, &o.controls));
        let drafted = self.draft.as_ref().map(|d| (&d.snapshot_id, &d.controls));
        let (_, controls) = observed.or(drafted).filter(|(id, _)| *id == snapshot_id)?;
        Some(controls.clone())
    }

    pub fn begin_read(&mut self) -> Option<ReadTicket> {
        if self.phase != Phase::Observing || self.running.is_some() || self.reading.is_some() {
            return None;
        }
        self.reads += 1;
        let cancel = CuaCancellation::new();
        self.reading = Some((self.reads, cancel.clone()));
        Some(ReadTicket {
            number: self.reads,
            session: self.session.clone(),
            window: self.window.clone(),
            cancel,
        })
    }

    /// False once anything has interrupted that read. Its token cannot tell,
    /// because the capture also cancels it at a normal end.
    pub fn is_reading(&self, ticket: u64) -> bool {
        matches!(&self.reading, Some((number, _)) if *number == ticket)
    }

    /// The Accessibility part of a read. A repeated read replaces it.
    pub fn drafted(&mut self, ticket: u64, draft: Draft) {
        if !self.is_reading(ticket) {
            return;
        }
        self.basis.observation += 1;
        self.emit(Kind::Planning {
            basis: self.basis,
            snapshot_id: draft.snapshot_id.clone(),
        });
        self.draft = Some(draft);
    }

    pub fn observed(&mut self, ticket: u64, observation: Result<Observation, PauseReason>) {
        // An interruption since the read began makes its result void.
        if !self.is_reading(ticket) {
            return;
        }
        self.reading = None;
        let observation = match observation {
            Ok(observation) if observation.actionable => observation,
            result => {
                self.pause(result.err().unwrap_or(PauseReason::ObservationFailed));
                return;
            }
        };
        // One snapshot is one read, so its controls need no comparison. Its
        // bounds do: the tree and the pixels can disagree about a window that
        // moved away and came back.
        let early_read_holds = self.draft.take().is_some_and(|draft| {
            !observation.changed
                && draft.snapshot_id == observation.snapshot_id
                && draft.bounds == observation.bounds
        });
        if !early_read_holds {
            // Makes every plan from the early read stale.
            self.basis.observation += 1;
        }
        self.phase = Phase::Ready;
        self.early_read_holds = Some(early_read_holds);
        self.emit(Kind::Ready {
            basis: self.basis,
            appshot_id: observation.appshot_id.clone(),
            snapshot_id: observation.snapshot_id.clone(),
            early_read_holds,
        });
        self.observation = Some(observation);
    }

    pub fn step(&mut self, command: u64, step: MacSequenceEvidence) {
        let Some(run) = self.running.as_mut().filter(|run| run.command == command) else {
            return;
        };
        run.verified += 1;
        let remaining = run.steps.len().saturating_sub(run.verified);
        let after_intent = run.superseded;
        self.emit(Kind::Verified {
            command,
            step,
            remaining,
            after_intent,
        });
    }

    /// `None` means the result was lost, so the next press may have happened.
    pub fn finish(&mut self, command: u64, receipt: Option<MacSequenceReceipt>, now: Instant) {
        let Some(run) = self.running.take_if(|run| run.command == command) else {
            return;
        };
        self.touch(now);
        let (stop, verified, possible_write, skipped) = match receipt {
            Some(receipt) => (
                receipt.stop,
                receipt.verified.iter().map(|step| step.id).collect(),
                receipt.last_possible_write,
                receipt.skipped,
            ),
            None => {
                let (verified, rest) = run.steps.split_at(run.verified);
                let skipped = rest.get(1..).unwrap_or_default().to_vec();
                (
                    Stop::Unknown,
                    verified.to_vec(),
                    rest.first().copied(),
                    skipped,
                )
            }
        };
        // The turn cancels its token whenever it ends, so the token cannot tell.
        let interrupted = self.phase != Phase::Working;
        match stop {
            Stop::Complete => {}
            Stop::Unknown => {
                self.emit(Kind::Unknown {
                    command,
                    verified,
                    possible_write,
                    skipped,
                });
                self.close(CloseReason::UncertainWrite);
            }
            Stop::Cancelled if run.superseded && !interrupted => self.emit(Kind::Superseded {
                command,
                verified,
                skipped,
            }),
            Stop::Cancelled | Stop::Refused | Stop::Deadline => self.emit(Kind::Cancelled {
                command,
                reason: match stop {
                    Stop::Deadline => CancelReason::Deadline,
                    _ if interrupted => CancelReason::Interrupted,
                    Stop::Refused => CancelReason::Refused,
                    _ => CancelReason::Requested,
                },
                verified,
                skipped,
            }),
        }
        if self.phase == Phase::Working {
            self.phase = Phase::Observing;
        }
        self.settle();
    }

    fn touch(&mut self, now: Instant) {
        self.idle_at = now + IDLE;
    }

    /// Ends everything that relied on the current authority.
    fn invalidate(&mut self) {
        self.basis.control += 1;
        self.observation = None;
        self.early_read_holds = None;
        self.draft = None;
        if let Some((_, cancel)) = self.reading.take() {
            cancel.cancel();
        }
        if let Some(run) = &self.running {
            run.stop.now.cancel();
        }
    }

    /// A close completes only after all native work has drained.
    fn settle(&mut self) {
        if let Phase::Closing(reason) = self.phase
            && self.running.is_none()
            && !self.served
        {
            self.phase = Phase::Closed;
            self.emit(Kind::Closed { reason });
        }
    }

    fn revision(&mut self, cause: Cause) {
        self.emit(Kind::Revision {
            basis: self.basis,
            cause,
        });
    }

    fn emit(&mut self, event: Kind) {
        self.seq += 1;
        if self.journal.len() == JOURNAL {
            self.journal.pop_front();
        }
        self.journal.push_back(Event {
            v: VERSION,
            session: self.session.clone(),
            seq: self.seq,
            event,
        });
    }
}
