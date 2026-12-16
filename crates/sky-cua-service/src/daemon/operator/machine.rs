//! Session state without I/O. Every method returns at once, so a stop waits
//! for no model, desktop, subscriber or cleanup work.
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use sky_cua_platform::model::{
    CuaCancellation, MacSequenceEvidence, MacSequenceReceipt, MacSequenceStop as Stop,
    MacWindowTarget,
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
    /// Cancelled when the grant ends, so whatever relies on it ends without
    /// the session loop.
    ended: CuaCancellation,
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
    /// Nothing changed between the Accessibility read and the pixels. Missing
    /// evidence does not count.
    pub verified: bool,
    pub controls: Arc<ControlMap>,
}

/// An observation whose read has not finished.
struct Draft {
    snapshot_id: String,
    controls: Arc<ControlMap>,
    /// Waits for the finished observation. Nothing has been admitted.
    held: Option<Command>,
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
    reading: Option<(u64, CuaCancellation)>,
    draft: Option<Draft>,
    reads: u64,
    /// The grant and the read that the last preview was opened for.
    previewed: Option<(u64, u64)>,
    running: Option<Running>,
    last_command: u64,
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
            reading: None,
            draft: None,
            reads: 0,
            previewed: None,
            running: None,
            last_command: 0,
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

    pub fn window(&self) -> &MacWindowTarget {
        &self.window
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

    /// Renews a live grant. One that has already expired ends first.
    pub fn authorize(&mut self, scope: Scope, ttl: Duration, now: Instant) {
        self.expire(now);
        if self.over() {
            return;
        }
        self.generation += 1;
        let grant = &mut self.grants[scope as usize];
        let ended = grant.take().map(|grant| grant.ended).unwrap_or_default();
        *grant = Some(Grant {
            generation: self.generation,
            expires: now + ttl,
            ended,
        });
        self.touch(now);
        if scope == Scope::Mutation && self.phase == Phase::Stopped {
            self.basis.control += 1;
            self.phase = Phase::Observing;
            self.revision(Cause::Authorized);
        }
    }

    pub fn revoke(&mut self, scope: Scope) {
        self.withdraw(scope, Cause::Revoked);
    }

    fn withdraw(&mut self, scope: Scope, cause: Cause) {
        let Some(grant) = self.grants[scope as usize].take() else {
            return;
        };
        grant.ended.cancel();
        if scope == Scope::Preview {
            // Nothing can confirm an early plan now.
            self.refuse_held();
            self.draft = None;
        }
        if scope != Scope::Mutation || self.over() {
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
        for grant in self.grants.iter().flatten() {
            grant.ended.cancel();
        }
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
            Body::Propose { command } => return self.admit(*command, now).ok().flatten(),
            Body::Revise {} => self.revise(),
            Body::Cancel { command } => {
                if let Some(run) = self.running.as_ref().filter(|run| run.command == command) {
                    run.stop.between_steps.cancel();
                } else if let Some(held) = self.take_held(|held| held.id == command) {
                    self.emit(Kind::Cancelled {
                        command,
                        reason: CancelReason::Requested,
                        verified: vec![],
                        skipped: held.plan.steps().iter().map(|step| step.id).collect(),
                    });
                }
            }
            Body::Pause {} => self.pause(PauseReason::Requested),
            Body::Stop {} => self.close(CloseReason::Requested),
        }
        None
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
        self.refuse_held();
        // The observation still holds, so a new plan needs no new read.
        self.revision(Cause::Intent);
    }

    /// Returns the command to run now. `None` means that it waits for the
    /// read in progress.
    pub fn admit(&mut self, command: Command, now: Instant) -> Result<Option<Admitted>, Refusal> {
        let repeated = command.id <= self.last_command;
        self.last_command = self.last_command.max(command.id);
        let checked = if repeated {
            Err(Refusal::Duplicate)
        } else {
            self.check(&command, now)
        };
        if let Err(reason) = checked {
            return Err(self.refuse(command.id, reason));
        }
        // An observation supports one command.
        if let Some(observation) = self.observation.take() {
            return Ok(Some(self.start(command, observation)));
        }
        if let Some(draft) = &mut self.draft {
            draft.held = Some(command);
        }
        Ok(None)
    }

    fn start(&mut self, command: Command, observation: Observation) -> Admitted {
        let stop = Stops::default();
        self.phase = Phase::Working;
        self.running = Some(Running {
            command: command.id,
            steps: command.plan.steps().iter().map(|step| step.id).collect(),
            verified: 0,
            superseded: false,
            stop: stop.clone(),
        });
        Admitted {
            command: command.id,
            session: self.session.clone(),
            appshot_id: observation.appshot_id,
            plan: command.plan,
            stop,
        }
    }

    fn check(&self, command: &Command, now: Instant) -> Result<(), Refusal> {
        let current = match (self.phase, &self.observation, &self.draft) {
            (Phase::Ready, Some(observation), _) => &observation.snapshot_id,
            (Phase::Observing, _, Some(draft)) if draft.held.is_none() => &draft.snapshot_id,
            (Phase::Observing, _, Some(_)) => return Err(Refusal::Busy),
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

    fn refuse(&mut self, command: u64, reason: Refusal) -> Refusal {
        if !self.over() {
            self.emit(Kind::Refused { command, reason });
        }
        reason
    }

    fn take_held(&mut self, accept: impl FnOnce(&mut Command) -> bool) -> Option<Command> {
        self.draft.as_mut()?.held.take_if(accept)
    }

    fn refuse_held(&mut self) {
        if let Some(held) = self.take_held(|_| true) {
            self.refuse(held.id, Refusal::Stale);
        }
    }

    /// What a planner may see of the current observation, finished or not.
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

    /// Call while no preview is open. Returns what ends the preview to open.
    /// Due once for each grant and each read, so one that ended is replaced
    /// and one that cannot open is not retried in a loop.
    pub fn begin_preview(&mut self, now: Instant) -> Option<CuaCancellation> {
        let due = Some((self.grant(Scope::Preview, now)?, self.reads));
        if self.previewed == due {
            return None;
        }
        self.previewed = due;
        let grant = self.grants[Scope::Preview as usize].as_ref();
        grant.map(|grant| grant.ended.clone())
    }

    /// The Accessibility part of a read. A repeated read replaces it.
    pub fn drafted(&mut self, ticket: u64, snapshot_id: &str, controls: ControlMap) {
        if !self.is_reading(ticket) {
            return;
        }
        self.refuse_held();
        self.basis.observation += 1;
        self.draft = Some(Draft {
            snapshot_id: snapshot_id.to_owned(),
            controls: Arc::new(controls),
            held: None,
        });
        self.emit(Kind::Planning {
            basis: self.basis,
            snapshot_id: snapshot_id.to_owned(),
        });
    }

    /// Returns the command that waited for this observation, if it may run.
    pub fn observed(
        &mut self,
        ticket: u64,
        observation: Result<Observation, PauseReason>,
        now: Instant,
    ) -> Option<Admitted> {
        // An interruption since the read began makes its result void.
        if !self.is_reading(ticket) {
            return None;
        }
        self.reading = None;
        let observation = match observation {
            Ok(observation) if observation.actionable => observation,
            result => {
                self.pause(result.err().unwrap_or(PauseReason::ObservationFailed));
                return None;
            }
        };
        let previewed = self.grant(Scope::Preview, now).is_some();
        let confirmed = self.draft.as_ref().is_some_and(|draft| {
            previewed
                && observation.verified
                && draft.snapshot_id == observation.snapshot_id
                && draft.controls == observation.controls
        });
        if !confirmed {
            // Makes every plan from the draft stale, even one still to arrive.
            self.refuse_held();
            self.basis.observation += 1;
        }
        let held = self.draft.take().and_then(|draft| draft.held);
        self.phase = Phase::Ready;
        self.emit(Kind::Ready {
            basis: self.basis,
            appshot_id: observation.appshot_id.clone(),
            snapshot_id: observation.snapshot_id.clone(),
        });
        self.observation = Some(observation);

        let held = held?;
        if let Err(reason) = self.check(&held, now) {
            self.refuse(held.id, reason);
            return None;
        }
        let observation = self.observation.take()?;
        Some(self.start(held, observation))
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

    fn over(&self) -> bool {
        matches!(self.phase, Phase::Closing(_) | Phase::Closed)
    }

    fn touch(&mut self, now: Instant) {
        self.idle_at = now + IDLE;
    }

    /// Ends everything that relied on the current authority.
    fn invalidate(&mut self) {
        self.basis.control += 1;
        self.observation = None;
        self.refuse_held();
        self.draft = None;
        if let Some((_, cancel)) = self.reading.take() {
            cancel.cancel();
        }
        if let Some(run) = &self.running {
            run.stop.now.cancel();
        }
    }

    /// A close completes only after the last command has drained.
    fn settle(&mut self) {
        if let Phase::Closing(reason) = self.phase
            && self.running.is_none()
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
