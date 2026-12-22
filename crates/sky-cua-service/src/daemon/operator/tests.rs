use super::contract::{
    Basis, Body, CancelReason, Cause, Command, Control, Kind, Malformed, Message,
};
use super::machine::{Admitted, IDLE, JOURNAL};
use super::*;
use serde_json::{Value, json};
use sky_cua_platform::model::{
    CoordinateSpace, MacEffect, MacEffectOutcome, MacEffectReceipt, MacSequence,
    MacSequenceEvidence, MacSequenceStop, RectF,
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
        self.m.observed(ticket.number, observation(ticket.number));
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

    fn admit(&mut self, command: Command) -> Result<Admitted, Refusal> {
        self.m.admit(command, self.now)
    }

    fn run(&mut self, id: u64) -> Admitted {
        let command = self.command(id);
        self.admit(command)
            .map_err(|reason| format!("{reason:?}"))
            .unwrap()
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
        changed: false,
        bounds: bounds(0.0),
        controls: Arc::new(controls()),
    })
}

fn draft(number: u64) -> Draft {
    Draft {
        snapshot_id: format!("snapshot-{number}"),
        bounds: bounds(0.0),
        controls: Arc::new(controls()),
    }
}

fn bounds(x: f64) -> Option<RectF> {
    Some(RectF {
        x,
        y: 0.0,
        width: 400.0,
        height: 200.0,
        space: CoordinateSpace::DesktopLogical,
    })
}

fn controls() -> ControlMap {
    let control = Control {
        element_index: 0,
        role: "button".into(),
        name: Some("North".into()),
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
    bench.m.drafted(ticket.number, draft(4));
    assert!(!send(&mut bench.m), "the read has not finished");
    bench.m.observed(ticket.number, observation(4));
    assert!(send(&mut bench.m), "the same plan");
    bench.m.step(5, evidence(11, 8));
    bench.finish(5, receipt(MacSequenceStop::Unknown, &[11], Some(12), &[]));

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
    bench.m.observed(old.number, observation(1));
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
    bench.m.observed(old.number, observation(1));
    assert_eq!(bench.m.phase(), Phase::Observing);
    bench.m.observed(fresh.number, observation(2));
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
        bench.m.observed(ticket.number, result);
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

/// A read whose Accessibility part has arrived and whose pixels have not.
fn reading() -> (Bench, u64) {
    let mut bench = Bench::begin();
    bench.m.authorize(Scope::Mutation, TTL, bench.now);
    let ticket = bench.m.begin_read().unwrap().number;
    bench.m.drafted(ticket, draft(1));
    assert_eq!(bench.m.phase(), Phase::Observing);
    (bench, ticket)
}

#[test]
fn an_early_plan_runs_only_against_a_finished_read_that_still_matches_it() {
    type Change = fn(&mut Observation);
    let cases: [(&str, bool, Change); 4] = [
        ("unchanged", true, |_| {}),
        ("content", false, |o| o.changed = true),
        ("bounds", false, |o| o.bounds = bounds(1.0)),
        ("snapshot", false, |o| o.snapshot_id = "snapshot-9".into()),
    ];
    for (name, holds, change) in cases {
        let (mut bench, ticket) = reading();
        let mut early = bench.command(1);
        let sent = bench.admit(early.clone());
        assert_eq!(sent.err(), Some(Refusal::NotReady), "{name}");

        let mut result = observation(1).unwrap();
        change(&mut result);
        bench.m.observed(ticket, Ok(result));
        let Kind::Ready {
            early_read_holds, ..
        } = bench.last()
        else {
            panic!("{name}")
        };
        assert_eq!(early_read_holds, holds, "{name}");
        early.id = 2;
        let sent = bench.admit(early);
        assert_eq!(sent.is_ok(), holds, "{name}");
        if !holds {
            assert_eq!(sent.err(), Some(Refusal::Stale), "{name}");
            bench.run(3);
        }
        let shown = bench.m.controls("snapshot-1");
        assert!(shown.is_none(), "{name}: the command used it up");
    }

    // Without an early read there is nothing to confirm.
    assert!(matches!(
        Bench::ready().last(),
        Kind::Ready {
            early_read_holds: false,
            ..
        }
    ));
}

#[test]
fn every_interruption_makes_an_early_plan_stale() {
    type Interrupt = fn(&mut Bench, u64);
    let interruptions: [(&str, Interrupt); 7] = [
        ("intent", |b, _| {
            b.m.receive(OWNER, message(Body::Revise {}), b.now);
        }),
        ("pause", |b, _| b.m.pause(PauseReason::Activity)),
        ("revoke", |b, _| b.m.revoke(Scope::Mutation)),
        ("expiry", |b, _| {
            b.m.expire(b.now + TTL);
        }),
        ("stop", |b, _| b.m.close(CloseReason::Requested)),
        ("repeated read", |b, ticket| {
            b.m.drafted(ticket, draft(1));
        }),
        ("failed read", |b, ticket| {
            b.m.observed(ticket, Err(PauseReason::ObservationFailed));
        }),
    ];
    for (name, interrupt) in interruptions {
        let (mut bench, ticket) = reading();
        let mut early = bench.command(1);
        interrupt(&mut bench, ticket);
        bench.m.observed(ticket, observation(1));
        assert!(bench.admit(early.clone()).is_err(), "{name}");

        // Not even a new grant and a new read make it current.
        bench.m.authorize(Scope::Mutation, TTL, bench.now);
        let _ = bench.m.resume(bench.now);
        if let Some(next) = bench.m.begin_read() {
            bench.m.observed(next.number, observation(1));
        }
        early.id = 2;
        assert!(bench.admit(early).is_err(), "{name}");
    }
}

#[test]
fn a_planner_sees_only_the_current_controls() {
    let (mut bench, ticket) = reading();
    let shown = bench.m.controls("snapshot-1").unwrap();
    assert_eq!(*shown, controls());
    assert!(bench.m.controls("snapshot-0").is_none());
    bench.m.observed(ticket, observation(1));
    assert!(bench.m.controls("snapshot-1").is_some());
    bench.run(1);
    assert!(bench.m.controls("snapshot-1").is_none(), "used up");
    for mut bench in [Bench::ready(), reading().0] {
        bench.m.pause(PauseReason::Activity);
        assert!(bench.m.controls("snapshot-1").is_none());
    }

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

#[test]
fn random_orders_never_admit_or_keep_a_stale_command_1() {
    random_orders_never_admit_or_keep_a_stale_command(0..5_000);
}

#[test]
fn random_orders_never_admit_or_keep_a_stale_command_2() {
    random_orders_never_admit_or_keep_a_stale_command(5_000..10_000);
}

#[test]
fn random_orders_never_admit_or_keep_a_stale_command_3() {
    random_orders_never_admit_or_keep_a_stale_command(10_000..15_000);
}

#[test]
fn random_orders_never_admit_or_keep_a_stale_command_4() {
    random_orders_never_admit_or_keep_a_stale_command(15_000..20_000);
}

/// Derives authority from the events alone and compares it with the machine.
fn random_orders_never_admit_or_keep_a_stale_command(seeds: std::ops::Range<u64>) {
    let mut early_plans = 0;
    for seed in seeds {
        let mut rng = Rng(seed);
        let mut bench = Bench::ready();
        let mut tickets = vec![];
        let mut running: Option<(u64, Admitted)> = None;
        // The basis that a command needs.
        let mut authority = Some(bench.basis());
        // Numbers what the newest read showed, and whether it has finished.
        let (mut shown, mut finished) = (0, true);
        let mut history = vec![(bench.command(0), shown, finished)];
        let mut drafts = std::collections::HashSet::new();
        let mut next_id = 0;
        let mut seen = bench.m.seq();

        for _ in 0..40 {
            let mut started = None;
            match rng.below(16) {
                0 | 1 => tickets.extend(bench.m.begin_read()),
                2 | 3 if !tickets.is_empty() => {
                    let number = tickets.swap_remove(rng.below(tickets.len())).number;
                    // Most windows hold still during a read.
                    let changed = rng.below(4) == 0;
                    let current = bench.m.is_reading(number);
                    let result = observation(number).map(|o| Observation { changed, ..o });
                    bench.m.observed(number, result);
                    if current {
                        let Kind::Ready {
                            early_read_holds, ..
                        } = bench.last()
                        else {
                            panic!("seed {seed}")
                        };
                        let holds = drafts.contains(&number) && !changed;
                        assert_eq!(early_read_holds, holds, "seed {seed}");
                        shown += u64::from(!holds);
                    }
                }
                op @ (4..=6 | 14 | 15) => {
                    let early = history.iter().rfind(|(_, _, finished)| !finished);
                    let (mut command, planned_from, from_finished) = match early {
                        Some(early) if op > 13 => early.clone(),
                        _ if rng.below(3) > 0 => (bench.command(0), shown, finished),
                        _ => history[rng.below(history.len())].clone(),
                    };
                    let repeated = rng.below(4) == 0;
                    next_id += u64::from(!repeated);
                    command.id = next_id;
                    history.push((command.clone(), planned_from, from_finished));
                    let expected =
                        authority == Some(command.basis) && !repeated && running.is_none();
                    match bench.admit(command) {
                        Ok(job) => {
                            assert!(expected, "seed {seed}: ran without authority");
                            assert_eq!(planned_from, shown, "seed {seed}: the window changed");
                            early_plans += u64::from(!from_finished);
                            started = Some((next_id, job));
                        }
                        Err(reason) => assert!(!expected, "seed {seed}: {reason:?}"),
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
                    if bench.m.is_reading(number) {
                        drafts.insert(number);
                        shown += 1;
                    }
                    bench.m.drafted(number, draft(number));
                }
                _ => {}
            }

            let (missed, events) = bench.m.events_since(seen);
            assert_eq!(missed, 0);
            for event in events {
                seen += 1;
                assert_eq!(event.seq, seen, "seed {seed}");
                let ends = match event.event {
                    Kind::Planning { .. } => {
                        assert!(running.is_none(), "seed {seed}: planning during a command");
                        assert_eq!(authority, None, "seed {seed}");
                        finished = false;
                        false
                    }
                    Kind::Ready { basis, .. } => {
                        assert!(running.is_none(), "seed {seed}: ready during a command");
                        authority = Some(basis);
                        finished = true;
                        false
                    }
                    Kind::Revision {
                        basis,
                        cause: Cause::Intent,
                    } => {
                        authority = authority.map(|_| basis);
                        true
                    }
                    Kind::Revision { .. } | Kind::Paused { .. } => {
                        authority = None;
                        true
                    }
                    Kind::Closed { .. } => {
                        assert!(running.is_none(), "seed {seed}: closed before the drain");
                        assert_eq!(seen, bench.m.seq(), "seed {seed}: closed is last");
                        authority = None;
                        false
                    }
                    _ => false,
                };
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
        }
    }
    // The four parts together ran more than 50.
    assert!(early_plans > 12, "only {early_plans} early plans ran");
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
fn a_session_that_is_over_keeps_no_input() {
    let machine = Bench::begin().m;
    let control = super::Control(Arc::new(Shared {
        latest: watch::Sender::new(machine.seq()),
        machine: Mutex::new(machine),
        local_monitor: Mutex::new(None),
    }));
    let mut intake = Intake::default();
    intake.extend(b"{\"v\":1,");
    assert!(!drop_input_if_over(&control, &mut intake));
    assert_ne!(intake, Intake::default());
    control.stop();
    assert!(drop_input_if_over(&control, &mut intake));
    assert_eq!(intake, Intake::default());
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
