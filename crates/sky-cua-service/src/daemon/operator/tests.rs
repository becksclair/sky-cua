use super::contract::{
    Basis, Body, CancelReason, Cause, Command, Control, Kind, Malformed, Message,
};
use super::machine::{Admitted, IDLE, JOURNAL};
use super::*;
use serde_json::{Value, json};
use sky_cua_platform::model::{
    MacEffect, MacEffectOutcome, MacEffectReceipt, MacSequence, MacSequenceEvidence,
    MacSequenceStop,
};

pub(in crate::daemon) const OWNER: Caller = (15, 1);
const TTL: Duration = Duration::from_secs(30);

/// Seeded, so a failing schedule can be repeated.
pub(in crate::daemon) struct Rng(pub u64);

impl Rng {
    pub(in crate::daemon) fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % limit as u64) as usize
    }
}

pub(in crate::daemon) fn window() -> MacWindowTarget {
    MacWindowTarget {
        window_id: "34".into(),
        pid: 42,
    }
}

fn message(body: Body) -> Message {
    Message {
        v: 1,
        session: "synthetic".into(),
        body,
    }
}

fn plan(snapshot_id: &str) -> Plan {
    serde_json::from_value(json!({
        "kind": "sequence",
        "window": window(),
        "snapshot_id": snapshot_id,
        "deadline_unix_ms": 1_800_000_000_000_u64,
        "background_only": false,
        "reversible_presses": ["North", "South"],
        "steps": [
            {"id":11,"element_index":0,"effect":{"kind":"window_title","expected":"Nörth 東"}},
            {"id":12,"element_index":1,"effect":{"kind":"window_title","expected":"South"}},
        ],
    }))
    .unwrap()
}

fn sequence(command: &mut Command) -> &mut MacSequence {
    match &mut command.plan {
        Plan::Sequence(plan) => plan,
        Plan::Press(_) => unreachable!(),
    }
}

fn evidence(id: u16, revision: u64) -> MacSequenceEvidence {
    MacSequenceEvidence {
        id,
        elapsed_us: 21_000,
        effect: MacEffectReceipt {
            outcome: MacEffectOutcome::Verified,
            possible_write: true,
            revision,
            reads: 1,
            fallback_reads: 0,
        },
    }
}

fn receipt(
    stop: MacSequenceStop,
    verified: &[u16],
    wrote: Option<u16>,
    skipped: &[u16],
) -> Option<MacSequenceReceipt> {
    Some(MacSequenceReceipt {
        stop,
        verified: verified.iter().map(|id| evidence(*id, 1)).collect(),
        last_possible_write: wrote,
        skipped: skipped.to_vec(),
        revision: None,
    })
}

struct Bench {
    m: Machine,
    now: Instant,
}

impl Bench {
    fn begin() -> Self {
        let now = Instant::now();
        let m = Machine::begin("synthetic".into(), OWNER, window(), now);
        Self { m, now }
    }

    /// Authorized, with one current observation.
    fn ready() -> Self {
        let mut bench = Self::begin();
        bench.m.authorize(Scope::Mutation, TTL, bench.now);
        bench.observe();
        bench
    }

    fn observe(&mut self) {
        let ticket = self.m.begin_read().expect("a read was due");
        let now = self.now;
        let held = self
            .m
            .observed(ticket.number, observation(ticket.number), now);
        assert!(held.is_none());
        assert_eq!(self.m.phase(), Phase::Ready);
    }

    fn kinds(&self) -> Vec<Kind> {
        let (_, events) = self.m.events_since(0);
        events.into_iter().map(|event| event.event).collect()
    }

    fn last(&self) -> Kind {
        self.kinds().pop().unwrap()
    }

    fn basis(&self) -> Basis {
        let basis = |kind: &Kind| match kind {
            Kind::Planning { basis, .. }
            | Kind::Ready { basis, .. }
            | Kind::Revision { basis, .. } => Some(*basis),
            _ => None,
        };
        self.kinds().iter().rev().find_map(basis).unwrap()
    }

    fn command(&self, id: u64) -> Command {
        let snapshot = |kind: &Kind| match kind {
            Kind::Planning { snapshot_id, .. } | Kind::Ready { snapshot_id, .. } => {
                Some(snapshot_id.clone())
            }
            _ => None,
        };
        let snapshot = self.kinds().iter().rev().find_map(snapshot).unwrap();
        Command {
            id,
            basis: self.basis(),
            plan: plan(&snapshot),
        }
    }

    fn admit(&mut self, command: Command) -> Result<Option<Admitted>, Refusal> {
        self.m.admit(command, self.now)
    }

    fn run(&mut self, id: u64) -> Admitted {
        let command = self.command(id);
        self.admit(command)
            .map_err(|reason| format!("{reason:?}"))
            .unwrap()
            .expect("the command waits for a read")
    }

    fn finish(&mut self, id: u64, receipt: Option<MacSequenceReceipt>) {
        self.m.finish(id, receipt, self.now);
    }

    fn complete(&mut self, id: u64) {
        self.finish(
            id,
            receipt(MacSequenceStop::Complete, &[11, 12], Some(12), &[]),
        );
    }
}

fn observation(number: u64) -> Result<Observation, PauseReason> {
    Ok(Observation {
        appshot_id: format!("appshot-{number}"),
        snapshot_id: format!("snapshot-{number}"),
        actionable: true,
        verified: true,
        controls: Arc::new(controls("North")),
    })
}

fn controls(name: &str) -> ControlMap {
    let control = Control {
        element_index: 0,
        role: "button".into(),
        name: Some(name.into()),
        state_flags: vec!["enabled".into()],
        semantic_actions: vec!["click".into()],
    };
    ControlMap {
        window_title: Some("Untitled".into()),
        controls: vec![control],
    }
}

#[test]
fn transcript_covers_every_event_and_matches_the_machine() {
    let script: Vec<Value> = serde_json::from_str(include_str!("transcript-v1.json")).unwrap();
    let mut host = script
        .iter()
        .filter_map(|line| line.get("host"))
        .map(|line| {
            let message: Message = serde_json::from_value(line.clone()).unwrap();
            assert_eq!(serde_json::to_value(&message).unwrap(), *line);
            message
        });
    let mut bench = Bench::begin();
    let now = bench.now;
    let mut send = |m: &mut Machine| m.receive(OWNER, host.next().unwrap(), now).is_some();

    bench.m.authorize(Scope::Preview, TTL, now);
    bench.m.authorize(Scope::Mutation, TTL, now);
    bench.observe();
    assert!(send(&mut bench.m));
    assert!(!send(&mut bench.m), "revise");
    bench.m.step(1, evidence(11, 7));
    bench.finish(
        1,
        receipt(MacSequenceStop::Cancelled, &[11], Some(11), &[12]),
    );
    bench.observe();
    assert!(!send(&mut bench.m), "pause");
    bench.m.resume(now).unwrap();
    bench.observe();
    assert!(!send(&mut bench.m), "stale proposal");
    assert!(send(&mut bench.m));
    assert!(!send(&mut bench.m), "cancel");
    bench.finish(3, receipt(MacSequenceStop::Cancelled, &[], None, &[11]));
    let ticket = bench.m.begin_read().unwrap();
    bench
        .m
        .drafted(ticket.number, "snapshot-4", controls("North"));
    assert!(!send(&mut bench.m), "the read has not finished");
    let held = bench.m.observed(ticket.number, observation(4), now);
    assert_eq!(held.unwrap().command, 4);
    bench.m.step(4, evidence(11, 8));
    bench.finish(4, receipt(MacSequenceStop::Unknown, &[11], Some(12), &[]));

    let expected: Vec<_> = script.iter().filter_map(|line| line.get("event")).collect();
    let (missed, events) = bench.m.events_since(0);
    assert_eq!(missed, 0);
    let actual: Vec<_> = events
        .iter()
        .map(|event| serde_json::to_value(event).unwrap())
        .collect();
    assert_eq!(actual.iter().collect::<Vec<_>>(), expected);
    for kind in [
        "begin",
        "planning",
        "revision",
        "ready",
        "verified",
        "superseded",
        "paused",
        "cancelled",
        "unknown",
        "closed",
    ] {
        assert!(
            expected.iter().any(|event| event["event"]["type"] == kind),
            "{kind}"
        );
    }
}

#[test]
fn admission_needs_every_match_at_once() {
    type Change = fn(&mut Bench, &mut Command);
    let cases: [(Refusal, Change); 9] = [
        (Refusal::Stale, |_, c| c.basis.observation -= 1),
        (Refusal::Stale, |_, c| c.basis.control -= 1),
        (Refusal::Stale, |b, _| {
            let revise = message(Body::Revise {});
            assert!(b.m.receive(OWNER, revise, b.now).is_none());
        }),
        (Refusal::Duplicate, |_, c| c.id = 0),
        (Refusal::NoGrant, |b, _| b.now += TTL),
        (Refusal::OutOfScope, |_, c| {
            sequence(c).window.window_id = "35".into()
        }),
        (Refusal::OutOfScope, |_, c| {
            sequence(c).snapshot_id = "snapshot-0".into()
        }),
        (Refusal::Invalid, |_, c| sequence(c).steps[1].id = 11),
        (Refusal::NotReady, |b, _| b.m.pause(PauseReason::Activity)),
    ];
    for (i, (expected, change)) in cases.into_iter().enumerate() {
        let mut bench = Bench::ready();
        let mut command = bench.command(1);
        change(&mut bench, &mut command);
        assert_eq!(bench.admit(command).err(), Some(expected), "case {i}");
        assert!(matches!(bench.last(), Kind::Refused { reason, .. } if reason == expected));
    }

    let mut bench = Bench::ready();
    let command = bench.command(1);
    assert!(bench.admit(command).is_ok());
}

#[test]
fn a_single_press_needs_the_same_matches_and_a_sequence_keeps_its_limit() {
    type Change = fn(&mut Press);
    let press = |command: &mut Command, change: Change| {
        let plan = sequence(command);
        let mut press = Press {
            window: plan.window.clone(),
            snapshot_id: plan.snapshot_id.clone(),
            step: plan.steps[0].clone(),
        };
        change(&mut press);
        command.plan = Plan::Press(press);
    };
    let cases: [(Refusal, Change); 3] = [
        (Refusal::OutOfScope, |p| p.window.pid = 43),
        (Refusal::OutOfScope, |p| p.snapshot_id = "snapshot-0".into()),
        (Refusal::Invalid, |p| {
            p.step.effect = MacEffect::WindowTitle {
                expected: String::new(),
            };
        }),
    ];
    for (expected, change) in cases {
        let mut bench = Bench::ready();
        let mut command = bench.command(1);
        press(&mut command, change);
        assert_eq!(bench.admit(command).err(), Some(expected));
    }

    let mut bench = Bench::ready();
    let mut command = bench.command(1);
    press(&mut command, |_| {});
    let mut stale = command.clone();
    stale.id = 2;
    assert!(bench.admit(command).is_ok());
    bench.finish(1, receipt(MacSequenceStop::Complete, &[11], Some(11), &[]));
    bench.observe();
    assert_eq!(bench.admit(stale).err(), Some(Refusal::Stale));

    let mut short = bench.command(3);
    sequence(&mut short).steps.truncate(1);
    assert_eq!(bench.admit(short).err(), Some(Refusal::Invalid));
}

#[test]
fn a_foreign_caller_or_session_closes_without_running() {
    for (owner, session) in [((16, 1), "synthetic"), (OWNER, "earlier")] {
        let mut bench = Bench::ready();
        let message = Message {
            v: 1,
            session: session.into(),
            body: Body::Propose {
                command: Box::new(bench.command(1)),
            },
        };
        assert!(bench.m.receive(owner, message, bench.now).is_none());
        assert_eq!(
            bench.last(),
            Kind::Closed {
                reason: CloseReason::Foreign
            }
        );
    }
}

#[test]
fn a_command_id_runs_once_even_with_a_current_basis() {
    let mut bench = Bench::ready();
    bench.run(5);
    let again = bench.command(5);
    assert_eq!(bench.admit(again).err(), Some(Refusal::Duplicate));
    let second = bench.command(6);
    assert_eq!(bench.admit(second).err(), Some(Refusal::Busy));
    bench.complete(5);
    bench.observe();
    for id in [5, 6] {
        let replay = bench.command(id);
        assert_eq!(bench.admit(replay).err(), Some(Refusal::Duplicate));
    }
    bench.run(7);
}

#[test]
fn sessions_start_stopped_and_grants_stay_separate() {
    let mut bench = Bench::begin();
    assert_eq!(bench.m.phase(), Phase::Stopped);
    for scope in [Scope::Preview, Scope::Guidance] {
        bench.m.authorize(scope, TTL, bench.now);
        assert!(bench.m.begin_read().is_none(), "{scope:?}");
    }
    assert_eq!(bench.m.resume(bench.now), Err(Refusal::NotReady));
    bench.m.authorize(Scope::Mutation, TTL, bench.now);
    bench.observe();

    let preview = bench.m.grant(Scope::Preview, bench.now).unwrap();
    bench.m.revoke(Scope::Preview);
    assert_eq!(bench.m.grant(Scope::Preview, bench.now), None);
    assert_eq!(bench.m.phase(), Phase::Ready);
    bench.m.authorize(Scope::Preview, TTL, bench.now);
    assert_ne!(bench.m.grant(Scope::Preview, bench.now), Some(preview));

    let job = bench.run(1);
    bench.m.revoke(Scope::Mutation);
    assert!(job.stop.now.is_cancelled());
    assert_eq!(bench.m.phase(), Phase::Stopped);
    assert!(bench.m.grant(Scope::Guidance, bench.now).is_some());
}

#[test]
fn an_interruption_voids_reads_and_only_consent_resumes() {
    let mut bench = Bench::begin();
    bench.m.authorize(Scope::Mutation, TTL, bench.now);
    let old = bench.m.begin_read().unwrap();
    bench.m.pause(PauseReason::Activity);
    assert!(old.cancel.is_cancelled());
    assert!(
        bench
            .m
            .observed(old.number, observation(1), bench.now)
            .is_none()
    );
    assert_eq!(bench.m.phase(), Phase::Paused);

    // Renewed or withdrawn authority leaves the pause in force.
    bench.m.authorize(Scope::Mutation, TTL, bench.now);
    assert_eq!(bench.m.phase(), Phase::Paused);
    bench.m.revoke(Scope::Mutation);
    assert_eq!(bench.m.resume(bench.now), Err(Refusal::NoGrant));
    bench.m.authorize(Scope::Mutation, TTL, bench.now);
    assert_eq!(bench.m.phase(), Phase::Paused);

    bench.m.resume(bench.now).unwrap();
    let fresh = bench.m.begin_read().unwrap();
    assert!(
        bench
            .m
            .observed(old.number, observation(1), bench.now)
            .is_none()
    );
    assert_eq!(bench.m.phase(), Phase::Observing);
    assert!(
        bench
            .m
            .observed(fresh.number, observation(2), bench.now)
            .is_none()
    );
    assert_eq!(bench.m.phase(), Phase::Ready);
}

#[test]
fn an_observation_that_supports_no_input_pauses() {
    let failed = PauseReason::ObservationFailed;
    let unusable = observation(1).map(|o| Observation {
        actionable: false,
        ..o
    });
    for (result, reason) in [
        (Err(failed), failed),
        (unusable, failed),
        (Err(PauseReason::Unmonitored), PauseReason::Unmonitored),
    ] {
        let mut bench = Bench::begin();
        bench.m.authorize(Scope::Mutation, TTL, bench.now);
        let ticket = bench.m.begin_read().unwrap();
        assert!(bench.m.observed(ticket.number, result, bench.now).is_none());
        assert_eq!(bench.last(), Kind::Paused { reason });
    }
}

#[test]
fn close_waits_for_the_drain_and_an_uncertain_write_ends_the_session() {
    let mut bench = Bench::ready();
    let job = bench.run(1);
    bench.m.close(CloseReason::Requested);
    bench.m.close(CloseReason::Idle);
    assert!(job.stop.now.is_cancelled());
    assert_eq!(bench.m.phase(), Phase::Closing(CloseReason::Requested));
    bench.finish(9, None);
    assert_eq!(bench.m.phase(), Phase::Closing(CloseReason::Requested));
    bench.finish(1, receipt(MacSequenceStop::Cancelled, &[], None, &[11, 12]));
    let end = bench.kinds().split_off(3);
    assert_eq!(
        end,
        [
            Kind::Cancelled {
                command: 1,
                reason: CancelReason::Interrupted,
                verified: vec![],
                skipped: vec![11, 12]
            },
            Kind::Closed {
                reason: CloseReason::Requested
            },
        ]
    );

    // A lost result after one proven step leaves the next one uncertain.
    let mut bench = Bench::ready();
    bench.run(1);
    bench.m.step(1, evidence(11, 1));
    bench.finish(1, None);
    let end = bench.kinds().split_off(4);
    assert_eq!(
        end,
        [
            Kind::Unknown {
                command: 1,
                verified: vec![11],
                possible_write: Some(12),
                skipped: vec![]
            },
            Kind::Closed {
                reason: CloseReason::UncertainWrite
            },
        ]
    );
    bench.m.authorize(Scope::Mutation, TTL, bench.now);
    assert_eq!(bench.m.resume(bench.now), Err(Refusal::NotReady));
    assert!(bench.m.begin_read().is_none());
}

#[test]
fn new_intent_stops_between_steps_and_a_pause_stops_at_once() {
    for body in [Body::Revise {}, Body::Cancel { command: 1 }] {
        let mut bench = Bench::ready();
        let job = bench.run(1);
        bench
            .m
            .receive(OWNER, message(Body::Cancel { command: 2 }), bench.now);
        assert!(!job.stop.between_steps.is_cancelled());
        bench.m.receive(OWNER, message(body), bench.now);
        assert!(job.stop.between_steps.is_cancelled());
        assert!(!job.stop.now.is_cancelled());
    }
    let mut bench = Bench::ready();
    let job = bench.run(1);
    bench.m.receive(OWNER, message(Body::Pause {}), bench.now);
    assert!(job.stop.now.is_cancelled());

    // The turn guard cancels the same token when a run ends by itself.
    let mut bench = Bench::ready();
    let job = bench.run(1);
    bench.m.receive(OWNER, message(Body::Revise {}), bench.now);
    job.stop.now.cancel();
    let half = receipt(MacSequenceStop::Cancelled, &[11], Some(11), &[12]);
    bench.finish(1, half);
    assert!(matches!(bench.last(), Kind::Superseded { command: 1, .. }));
}

#[test]
fn limits_expire_without_a_message() {
    let mut bench = Bench::ready();
    let job = bench.run(1);
    assert_eq!(bench.m.expire(bench.now), Some(bench.now + TTL));
    bench.m.expire(bench.now + TTL);
    assert!(job.stop.now.is_cancelled());
    assert!(matches!(
        bench.last(),
        Kind::Revision {
            cause: Cause::Expired,
            ..
        }
    ));

    let mut bench = Bench::begin();
    assert_eq!(bench.m.expire(bench.now), Some(bench.now + IDLE));
    assert_eq!(bench.m.expire(bench.now + IDLE), None);
    assert_eq!(
        bench.last(),
        Kind::Closed {
            reason: CloseReason::Idle
        }
    );
}

/// One command waits for a read whose Accessibility part has arrived.
fn waiting() -> (Bench, u64) {
    let mut bench = Bench::begin();
    bench.m.authorize(Scope::Preview, 2 * TTL, bench.now);
    bench.m.authorize(Scope::Mutation, TTL, bench.now);
    let ticket = bench.m.begin_read().unwrap().number;
    bench.m.drafted(ticket, "snapshot-1", controls("North"));
    let command = bench.command(1);
    assert!(matches!(bench.admit(command), Ok(None)));
    assert_eq!(bench.m.phase(), Phase::Observing);
    (bench, ticket)
}

#[test]
fn an_early_plan_runs_only_when_the_finished_observation_confirms_it() {
    let (mut bench, ticket) = waiting();
    let early = bench.basis();
    let mut other = bench.command(2);
    assert_eq!(bench.admit(other.clone()).err(), Some(Refusal::Busy));
    let again = bench.command(1);
    assert_eq!(bench.admit(again).err(), Some(Refusal::Duplicate));
    let held = bench.m.observed(ticket, observation(1), bench.now).unwrap();
    assert_eq!((held.command, held.appshot_id.as_str()), (1, "appshot-1"));
    assert_eq!(bench.m.phase(), Phase::Working);
    assert_eq!(bench.basis(), early);
    other.id = 3;
    assert_eq!(bench.admit(other).err(), Some(Refusal::Busy));

    type Change = fn(&mut Observation);
    let differences: [(&str, Change); 4] = [
        ("label", |o| o.controls = Arc::new(controls("South"))),
        ("title", |o| {
            Arc::make_mut(&mut o.controls).window_title = None;
        }),
        ("snapshot", |o| o.snapshot_id = "snapshot-9".into()),
        ("confidence", |o| o.verified = false),
    ];
    for (name, change) in differences {
        let (mut bench, ticket) = waiting();
        let early = bench.command(2);
        let mut result = observation(1).unwrap();
        change(&mut result);
        let held = bench.m.observed(ticket, Ok(result), bench.now);
        assert!(held.is_none(), "{name}");
        let refused = Kind::Refused {
            command: 1,
            reason: Refusal::Stale,
        };
        assert!(bench.kinds().contains(&refused), "{name}");
        // A plan that was still on its way is stale too.
        assert_eq!(bench.admit(early).err(), Some(Refusal::Stale), "{name}");
        // The finished observation supports a plan of its own.
        bench.run(3);
    }

    let (mut bench, ticket) = waiting();
    let late = bench.now + TTL;
    assert!(bench.m.observed(ticket, observation(1), late).is_none());
    assert!(matches!(
        bench.last(),
        Kind::Refused {
            command: 1,
            reason: Refusal::NoGrant
        }
    ));
}

#[test]
fn an_early_plan_needs_a_preview_grant_that_is_still_live() {
    // The clock decides, even when nothing has applied the expiry.
    let (mut bench, ticket) = waiting();
    bench.m.authorize(Scope::Preview, TTL / 2, bench.now);
    let late = bench.now + TTL / 2;
    assert!(bench.m.observed(ticket, observation(1), late).is_none());
    assert_eq!(bench.m.phase(), Phase::Ready);
    // The same plan can run against the finished observation.
    bench.run(2);

    // A new grant does not bring back a plan that the old one dropped.
    let (mut bench, ticket) = waiting();
    let early = bench.command(2);
    bench.m.revoke(Scope::Preview);
    bench.m.authorize(Scope::Preview, TTL, bench.now);
    assert_eq!(bench.admit(early.clone()).err(), Some(Refusal::NotReady));
    assert!(
        bench
            .m
            .observed(ticket, observation(1), bench.now)
            .is_none()
    );
    let early = Command { id: 3, ..early };
    assert_eq!(bench.admit(early).err(), Some(Refusal::Stale));
    bench.run(4);
}

#[test]
fn a_preview_opens_for_its_own_grant_and_ends_with_it() {
    let mut bench = Bench::begin();
    let now = bench.now;
    assert!(bench.m.begin_preview(now).is_none());
    bench.m.authorize(Scope::Mutation, TTL, now);
    bench.m.authorize(Scope::Guidance, TTL, now);
    assert!(bench.m.begin_preview(now).is_none(), "another grant");

    bench.m.authorize(Scope::Preview, TTL, now);
    let ended = bench.m.begin_preview(now).unwrap();
    assert!(bench.m.begin_preview(now).is_none(), "one try");
    bench.observe();
    assert!(bench.m.begin_preview(now).is_some(), "one more per read");
    assert!(bench.m.begin_preview(now).is_none());
    bench.m.pause(PauseReason::Activity);
    bench.m.revoke(Scope::Mutation);
    bench.m.authorize(Scope::Preview, 2 * TTL, now);
    bench.m.expire(now + TTL);
    assert!(!ended.is_cancelled(), "a renewed preview goes on");
    bench.m.revoke(Scope::Preview);
    assert!(ended.is_cancelled());
    assert!(bench.m.begin_preview(now).is_none());

    type End = fn(&mut Bench);
    let ends: [(&str, End); 3] = [
        ("expiry", |b| {
            b.m.expire(b.now + TTL);
        }),
        ("late renewal", |b| {
            b.m.authorize(Scope::Preview, TTL, b.now + TTL);
        }),
        ("close", |b| b.m.close(CloseReason::Disconnected)),
    ];
    for (name, end) in ends {
        let mut bench = Bench::begin();
        bench.m.authorize(Scope::Preview, TTL, bench.now);
        let ended = bench.m.begin_preview(bench.now).unwrap();
        end(&mut bench);
        assert!(ended.is_cancelled(), "{name}");
        let next = bench.m.begin_preview(bench.now + TTL);
        assert!(next.is_none_or(|next| !next.is_cancelled()), "{name}");
    }
}

#[test]
fn every_interruption_drops_a_waiting_plan() {
    type Interrupt = fn(&mut Bench, u64);
    let interruptions: [(&str, Interrupt); 10] = [
        ("preview revoked", |b, _| b.m.revoke(Scope::Preview)),
        ("preview expired", |b, _| {
            b.m.authorize(Scope::Preview, TTL / 2, b.now);
            b.m.expire(b.now + TTL / 2);
        }),
        ("intent", |b, _| {
            b.m.receive(OWNER, message(Body::Revise {}), b.now);
        }),
        ("cancel", |b, _| {
            b.m.receive(OWNER, message(Body::Cancel { command: 1 }), b.now);
        }),
        ("pause", |b, _| b.m.pause(PauseReason::Activity)),
        ("revoke", |b, _| b.m.revoke(Scope::Mutation)),
        ("expiry", |b, _| {
            b.m.expire(b.now + TTL);
        }),
        ("stop", |b, _| b.m.close(CloseReason::Requested)),
        ("repeated read", |b, ticket| {
            b.m.drafted(ticket, "snapshot-1", controls("North"));
        }),
        ("failed read", |b, ticket| {
            assert!(
                b.m.observed(ticket, Err(PauseReason::ObservationFailed), b.now)
                    .is_none()
            );
        }),
    ];
    for (name, interrupt) in interruptions {
        let (mut bench, ticket) = waiting();
        interrupt(&mut bench, ticket);
        let ended = bench.kinds().iter().any(|kind| {
            matches!(
                kind,
                Kind::Refused { command: 1, .. } | Kind::Cancelled { command: 1, .. }
            )
        });
        assert!(ended, "{name}");
        let held = bench.m.observed(ticket, observation(1), bench.now);
        assert!(held.is_none(), "{name}");
    }
}

#[test]
fn a_planner_sees_only_the_current_controls() {
    let (mut bench, ticket) = waiting();
    let shown = bench.m.controls("snapshot-1").unwrap();
    assert_eq!(*shown, controls("North"));
    assert!(bench.m.controls("snapshot-0").is_none());
    assert!(
        bench
            .m
            .observed(ticket, observation(1), bench.now)
            .is_some()
    );
    assert!(bench.m.controls("snapshot-1").is_none(), "used up");
    let mut bench = Bench::ready();
    assert!(bench.m.controls("snapshot-1").is_some());
    bench.m.pause(PauseReason::Activity);
    assert!(bench.m.controls("snapshot-1").is_none());

    let node: sky_cua_platform::model::ElementNode = serde_json::from_value(json!({
        "element_index": 0, "role": "text field", "name": "Code", "value": "secret",
        "text": {"character_count": 6, "content": "secret"}, "state_flags": ["enabled"],
        "semantic_actions": [], "backend_ref": "secret",
        "bounds": {"x": 1.0, "y": 1.0, "width": 1.0, "height": 1.0, "space": "stream_pixels"},
    }))
    .unwrap();
    let shown = serde_json::to_string(&ControlMap::new(None, &[node])).unwrap();
    assert!(shown.contains("Code") && !shown.contains("secret"));
}

/// Derives authority from the events alone and compares it with the machine.
#[test]
fn random_orders_never_admit_or_keep_a_stale_command() {
    let mut overlapped = 0;
    for seed in 0..20_000 {
        let mut rng = Rng(seed);
        let mut bench = Bench::ready();
        bench.m.authorize(Scope::Preview, TTL, bench.now);
        let mut previewed = true;
        let mut tickets = vec![];
        let mut history = vec![bench.command(0)];
        let mut running: Option<(u64, Admitted)> = None;
        // The basis that a command needs, and whether its read has finished.
        let mut authority = Some((bench.basis(), true));
        let mut held = None;
        let mut drafts = std::collections::HashMap::new();
        let mut next_id = 0;
        let mut seen = bench.m.seq();

        for _ in 0..40 {
            let mut started = None;
            match rng.below(15) {
                0 | 1 => tickets.extend(bench.m.begin_read()),
                2 | 3 if !tickets.is_empty() => {
                    let ticket = tickets.swap_remove(rng.below(tickets.len()));
                    // Most windows have not changed since the early read.
                    let drafted = drafts.get(&ticket.number).filter(|_| rng.below(4) > 0);
                    let label = *drafted.unwrap_or(&["North", "South"][rng.below(2)]);
                    let verified = rng.below(4) > 0;
                    let result = observation(ticket.number).map(|o| Observation {
                        verified,
                        controls: Arc::new(controls(label)),
                        ..o
                    });
                    if let Some(job) = bench.m.observed(ticket.number, result, bench.now) {
                        assert!(verified && previewed, "seed {seed}: ran without evidence");
                        assert_eq!(drafts.get(&ticket.number), Some(&label), "seed {seed}");
                        assert_eq!(held.take(), Some(job.command), "seed {seed}");
                        overlapped += 1;
                        started = Some((job.command, job));
                    }
                }
                4..=6 => {
                    let current = rng.below(3) > 0;
                    let mut command = if current {
                        bench.command(0)
                    } else {
                        history[rng.below(history.len())].clone()
                    };
                    let repeated = rng.below(4) == 0;
                    next_id += u64::from(!repeated);
                    command.id = next_id;
                    history.push(command.clone());
                    let finished = authority
                        .filter(|(basis, _)| *basis == command.basis)
                        .filter(|_| !repeated && running.is_none() && held.is_none())
                        .map(|(_, finished)| finished);
                    match (bench.admit(command), finished) {
                        (Ok(Some(job)), Some(true)) => started = Some((next_id, job)),
                        (Ok(None), Some(false)) => held = Some(next_id),
                        (Err(_), None) => {}
                        (result, _) => panic!(
                            "seed {seed}: {finished:?} but {:?}",
                            result.map(|job| job.is_some())
                        ),
                    }
                }
                7 => {
                    let revise = message(Body::Revise {});
                    bench.m.receive(OWNER, revise, bench.now);
                }
                8 => bench.m.pause(PauseReason::Activity),
                9 => {
                    let _ = bench.m.resume(bench.now);
                }
                10 if rng.below(4) == 0 => {
                    bench.m.revoke(Scope::Mutation);
                    bench.m.authorize(Scope::Mutation, TTL, bench.now);
                }
                11 => {
                    if let Some((id, job)) = running.take() {
                        let stopped =
                            job.stop.now.is_cancelled() || job.stop.between_steps.is_cancelled();
                        let result = match rng.below(20) {
                            0 => None,
                            _ if stopped => {
                                receipt(MacSequenceStop::Cancelled, &[11], Some(11), &[12])
                            }
                            _ => receipt(MacSequenceStop::Complete, &[11, 12], Some(12), &[]),
                        };
                        bench.finish(id, result);
                    } else if rng.below(6) == 0 {
                        bench.m.close(CloseReason::Requested);
                    }
                }
                12 | 13 if !tickets.is_empty() => {
                    let number = tickets[rng.below(tickets.len())].number;
                    let label = ["North", "South"][rng.below(2)];
                    drafts.insert(number, label);
                    let snapshot = format!("snapshot-{number}");
                    bench.m.drafted(number, &snapshot, controls(label));
                }
                14 if rng.below(4) == 0 => {
                    bench.m.revoke(Scope::Preview);
                    if previewed {
                        // An early plan needs the preview from start to end.
                        authority = authority.filter(|(_, finished)| *finished);
                    }
                    previewed = false;
                }
                14 => {
                    bench.m.authorize(Scope::Preview, TTL, bench.now);
                    previewed = true;
                }
                _ => {}
            }

            let (missed, events) = bench.m.events_since(seen);
            assert_eq!(missed, 0);
            for event in events {
                seen += 1;
                assert_eq!(event.seq, seen, "seed {seed}");
                let ends = match event.event {
                    Kind::Planning { basis, .. } => {
                        assert!(running.is_none(), "seed {seed}: planning during a command");
                        assert_eq!(held, None, "seed {seed}: an old plan still waits");
                        authority = Some((basis, false));
                        false
                    }
                    Kind::Ready { basis, .. } => {
                        assert!(running.is_none(), "seed {seed}: ready during a command");
                        authority = Some((basis, true));
                        false
                    }
                    Kind::Revision {
                        basis,
                        cause: Cause::Intent,
                    } => {
                        authority = authority.map(|(_, finished)| (basis, finished));
                        true
                    }
                    Kind::Revision { .. } | Kind::Paused { .. } => {
                        authority = None;
                        true
                    }
                    // A repeated ID leaves the plan that already has it alone.
                    Kind::Refused { command, reason } if reason != Refusal::Duplicate => {
                        held = held.filter(|held| *held != command);
                        false
                    }
                    Kind::Closed { .. } => {
                        assert!(running.is_none(), "seed {seed}: closed before the drain");
                        assert_eq!(seen, bench.m.seq(), "seed {seed}: closed is last");
                        authority = None;
                        false
                    }
                    _ => false,
                };
                if ends {
                    assert_eq!(held, None, "seed {seed}: a stale plan still waits");
                }
                if let (true, Some((_, job))) = (ends, &running) {
                    assert!(
                        job.stop.now.is_cancelled() || job.stop.between_steps.is_cancelled(),
                        "seed {seed}: a stale command kept running"
                    );
                }
            }
            if started.is_some() {
                authority = None;
                running = started;
            }
            if authority.is_none() {
                assert_eq!(held, None, "seed {seed}: a plan waits for nothing");
            }
        }
    }
    assert!(overlapped > 100, "only {overlapped} early plans ran");
}

#[test]
fn the_journal_stays_bounded_and_reports_what_a_reader_missed() {
    let mut bench = Bench::ready();
    for _ in 0..3 * JOURNAL {
        let revise = message(Body::Revise {});
        bench.m.receive(OWNER, revise, bench.now);
    }
    bench.m.close(CloseReason::Requested);
    let (missed, events) = bench.m.events_since(0);
    assert_eq!(events.len(), JOURNAL);
    assert_eq!(missed + JOURNAL as u64, bench.m.seq());
    assert!(matches!(bench.last(), Kind::Closed { .. }));
}

#[test]
fn intake_waits_for_whole_lines_at_every_split() {
    let bench = Bench::ready();
    let messages = [
        Message {
            v: 1,
            session: "Süd 東京".into(),
            body: Body::Revise {},
        },
        Message {
            v: 1,
            session: "synthetic".into(),
            body: Body::Propose {
                command: Box::new(bench.command(1)),
            },
        },
    ];
    let mut wire = vec![];
    for message in &messages {
        serde_json::to_writer(&mut wire, message).unwrap();
        wire.push(b'\n');
    }
    for split in 0..=wire.len() {
        let mut intake = Intake::default();
        let mut found = vec![];
        for part in [&wire[..split], &wire[split..]] {
            intake.extend(part);
            while let Some(message) = intake.take() {
                found.push(message.unwrap());
            }
        }
        assert_eq!(found, messages, "split {split}");
    }

    // A complete object without its newline may still be cut off.
    let mut intake = Intake::default();
    intake.extend(&wire[..wire.len() - 1]);
    assert_eq!(intake.take(), Some(Ok(messages[0].clone())));
    assert_eq!(intake.take(), None);

    let newer = json!({"v":2,"session":"s","body":{"type":"stop"}});
    let extra = json!({"v":1,"session":"s","body":{"type":"stop","resume":true}});
    let authority = json!({"v":1,"session":"s","body":{"type":"authorize"}});
    let mut bad = [newer, extra, authority]
        .map(|v| v.to_string().into_bytes())
        .to_vec();
    bad.push(b"{\"v\":1,\"session\":\"\xff\",\"body\":{\"type\":\"stop\"}}".to_vec());
    bad.push(wire[..wire.len() / 2].to_vec());
    bad.push(vec![b' '; 64 * 1024 + 1]);
    for mut line in bad {
        line.push(b'\n');
        let mut intake = Intake::default();
        intake.extend(&line);
        // The half line holds one whole message before the broken one.
        let last = std::iter::from_fn(|| intake.take()).last();
        assert_eq!(last, Some(Err(Malformed)));
    }
}
