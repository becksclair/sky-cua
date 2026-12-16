use super::*;

const LIMIT: Duration = Duration::from_secs(2);

#[tokio::test]
async fn admission_and_delayed_plans_cannot_cross_the_hold_or_resume() {
    let session = Session::start().unwrap();
    let control = session.control();
    let old = session.epoch().unwrap();
    let signal = old.cancellation();
    let waiter = tokio::spawn(async move { signal.cancelled().await });
    tokio::task::yield_now().await;
    control.pause();
    tokio::time::timeout(LIMIT, waiter).await.unwrap().unwrap();
    assert_eq!(control.phase(), Phase::Paused(Reason::HostPause));
    assert!(session.epoch().is_err());
    assert_eq!(old.dispatch(|| panic!()), Err(Refusal::Interrupted));
    assert!(matches!(
        session.resume_after_user_request(|| None::<()>),
        Err(Refusal::ObservationRequired)
    ));
    assert!(
        session
            .resume_after_user_request(|| {
                control.interrupt(Reason::Activity);
                Some(1)
            })
            .is_err()
    );
    let (fresh, observation) = session.resume_after_user_request(|| Some(2)).unwrap();
    assert_eq!(observation, 2);
    assert_ne!(fresh.number(), old.number());
    assert!(old.cancellation().is_cancelled());
    assert_eq!(old.dispatch(|| panic!()), Err(Refusal::Interrupted));
    assert_eq!(fresh.dispatch(|| 5), Ok(5));
    control.stop();
    control.pause();
    assert_eq!(control.phase(), Phase::Stopped(Reason::HostStop));
    assert!(
        session
            .resume_after_user_request(|| -> Option<()> { panic!() })
            .is_err()
    );
}

#[test]
fn no_text_suffix_or_second_action_at_any_boundary() {
    for stop in 0..=4 {
        let session = Session::start().unwrap();
        let epoch = session.epoch().unwrap();
        let mut ledger = String::new();
        for (i, ch) in "abcd".chars().enumerate() {
            if i == stop {
                session.control().interrupt(Reason::Activity);
            }
            if epoch.dispatch(|| ledger.push(ch)).is_err() {
                break;
            }
        }
        assert_eq!(ledger, "abcd"[..stop]);
    }
}

#[test]
fn in_flight_down_finishes_before_its_one_up() {
    let session = Session::start().unwrap();
    let control = session.control();
    let epoch = session.epoch().unwrap();
    let (tx, rx) = mpsc::channel();
    let held = epoch
        .press(
            || {
                control.stop();
                assert_eq!(epoch.dispatch(|| panic!()), Err(Refusal::Interrupted));
                assert!(rx.try_recv().is_err());
            },
            move || tx.send("up").unwrap(),
        )
        .unwrap();
    assert_eq!(rx.recv_timeout(LIMIT).unwrap(), "up");
    assert!(held.release(LIMIT));
    assert!(rx.try_recv().is_err());
}

#[test]
fn writer_cannot_overtake_a_normal_release() {
    let session = Session::start().unwrap();
    let control = session.control();
    let epoch = session.epoch().unwrap();
    let (started, releasing) = mpsc::channel();
    let (finish, wait) = mpsc::channel();
    let held = epoch
        .press(
            || (),
            move || {
                started.send(()).unwrap();
                wait.recv_timeout(LIMIT).unwrap();
            },
        )
        .unwrap();
    drop(held);
    releasing.recv_timeout(LIMIT).unwrap();
    assert_eq!(control.phase(), Phase::Armed);
    assert!(!control.wait_idle(Duration::ZERO));
    assert_eq!(epoch.dispatch(|| panic!()), Err(Refusal::InputBusy));
    finish.send(()).unwrap();
    assert!(control.wait_idle(LIMIT));
    assert_eq!(epoch.dispatch(|| 1), Ok(1));
}

#[test]
fn cleanup_ignores_stalled_writer_host_and_disconnect_during_release() {
    let session = Session::start().unwrap();
    let control = session.control();
    let epoch = session.epoch().unwrap();
    let (log, seen) = mpsc::channel();
    let (ack, wait) = mpsc::channel();
    let shift = log.clone();
    let modifier = epoch
        .press(|| (), move || shift.send("shift up").unwrap())
        .unwrap();
    let button = epoch
        .press(
            || (),
            move || {
                log.send("mouse up").unwrap();
                wait.recv_timeout(LIMIT).unwrap();
            },
        )
        .unwrap();
    epoch
        .dispatch(|| {
            control.pause();
            // Writer still owns this primitive. No host consumes the signal.
            assert_eq!(seen.recv_timeout(LIMIT).unwrap(), "mouse up");
            drop(session);
            assert_eq!(control.phase(), Phase::Stopped(Reason::Disconnected));
            drop(button);
            drop(modifier);
            ack.send(()).unwrap();
            assert_eq!(seen.recv_timeout(LIMIT).unwrap(), "shift up");
            assert!(!control.wait_idle(Duration::ZERO));
        })
        .unwrap();
    assert!(control.wait_idle(LIMIT));
    assert!(seen.try_recv().is_err());
    assert_eq!(epoch.dispatch(|| panic!()), Err(Refusal::Interrupted));
}

#[test]
fn no_up_for_rejected_down_or_already_released_key() {
    let session = Session::start().unwrap();
    let epoch = session.epoch().unwrap();
    let (tx, rx) = mpsc::channel();
    let key = epoch.press(|| (), move || tx.send(1).unwrap()).unwrap();
    assert!(key.release(LIMIT));
    session.control().stop();
    assert!(epoch.press(|| panic!(), || panic!()).is_err());
    assert_eq!(rx.into_iter().collect::<Vec<_>>(), [1]);
}

#[test]
fn suspended_monitor_refuses_dispatch_before_watchdog_wakes() {
    let session = Session::start().unwrap();
    let epoch = session.epoch().unwrap();
    let control = session.control();
    let now = Instant::now();
    let mut state = control.lock();
    state.heartbeat = Some(now);
    assert!(!state.expired(now + MONITOR_TIMEOUT - Duration::from_nanos(1)));
    assert!(state.expired(now + MONITOR_TIMEOUT));
    state.heartbeat = Some(now - MONITOR_TIMEOUT);
    drop(state);
    assert_eq!(epoch.dispatch(|| panic!()), Err(Refusal::Interrupted));
}

#[test]
fn every_loss_of_authority_is_terminal() {
    for reason in [
        Reason::MonitorLost,
        Reason::SessionInactive,
        Reason::Disconnected,
        Reason::Escape,
    ] {
        let session = Session::start().unwrap();
        let old = session.epoch().unwrap();
        session.control().interrupt(reason);
        assert!(old.cancellation().is_cancelled());
        assert_eq!(session.control().phase(), Phase::Stopped(reason));
        assert!(session.resume_after_user_request(|| Some(())).is_err());
    }
}

#[test]
fn the_owner_hears_each_interruption_and_resumes_around_its_own_observation() {
    let session = Session::start().unwrap();
    let control = session.control();
    let (heard, next) = mpsc::channel();
    let tell: OnInterrupt = Arc::new(move |why| heard.send(why).unwrap());
    assert!(control.0.interrupted.set(tell).is_ok());

    let mark = session.mark();
    assert!(session.ready(mark));
    control.interrupt(Reason::Activity);
    assert_eq!(next.try_recv(), Ok(Interruption::Activity));
    assert!(
        !session.ready(mark),
        "the observation predates the activity"
    );
    assert_eq!(control.phase(), Phase::Paused(Reason::Activity));

    let mark = session.mark();
    control.interrupt(Reason::Activity);
    assert_eq!(
        next.try_recv(),
        Ok(Interruption::Activity),
        "repeated input"
    );
    assert!(!session.ready(mark));
    assert!(session.ready(session.mark()));
    assert_eq!(control.phase(), Phase::Armed);
    assert!(
        !session.ready(mark),
        "armed again, but for a later observation"
    );

    let mark = session.mark();
    control.pause();
    assert!(next.try_recv().is_err(), "the owner paused it");
    assert!(!session.ready(mark));
    control.interrupt(Reason::Escape);
    assert_eq!(next.try_recv(), Ok(Interruption::Escape));
    assert!(!session.ready(session.mark()));
    control.interrupt(Reason::MonitorLost);
    assert!(next.try_recv().is_err(), "a stop is final");
}

#[test]
fn the_owner_hears_nothing_from_a_monitor_that_never_became_ready() {
    type Watch = fn(&Control, mpsc::SyncSender<()>) -> Reason;
    let attempts: [(&str, Interruption, Watch); 6] = [
        ("no tap", Interruption::Lost, |_, _| Reason::MonitorLost),
        ("no console", Interruption::Lost, |control, _ready| {
            control.interrupt(Reason::SessionInactive);
            Reason::SessionInactive
        }),
        ("never ready", Interruption::Lost, |control, ready| {
            drop(ready);
            until_stopped(control)
        }),
        // These come before the monitor says that it is ready.
        ("escape", Interruption::Escape, |control, ready| {
            control.interrupt(Reason::Escape);
            ready.send(()).unwrap();
            Reason::MonitorLost
        }),
        ("activity", Interruption::Activity, |control, ready| {
            control.interrupt(Reason::Activity);
            ready.send(()).unwrap();
            until_stopped(control)
        }),
        ("loss", Interruption::Lost, |control, ready| {
            control.interrupt(Reason::MonitorLost);
            ready.send(()).unwrap();
            Reason::MonitorLost
        }),
    ];
    for (name, expected, watch) in attempts {
        let (heard, next) = mpsc::channel();
        let tell: OnInterrupt = Arc::new(move |why| heard.send(why).unwrap());
        let refused = Session::watched_by(tell, watch).err();
        assert_eq!(refused, Some(expected), "{name}");
        // Every sender is gone, so nothing can still arrive.
        let told = next.recv_timeout(LIMIT);
        assert_eq!(told, Err(mpsc::RecvTimeoutError::Disconnected), "{name}");
    }
}

#[test]
fn an_interruption_during_arming_is_reported_exactly_once() {
    let (heard, next) = mpsc::channel();
    let tell: OnInterrupt = Arc::new(move |why| heard.send(why).unwrap());
    let (seen, owner) = mpsc::channel();
    let session = Session::watched_by(tell, move |control, ready| {
        let state = control.lock();
        ready.send(()).unwrap();
        // Arming cannot check the phase yet, so it may not add the owner yet.
        std::thread::sleep(Duration::from_millis(50));
        seen.send(control.0.interrupted.get().is_some()).unwrap();
        drop(state);
        until_stopped(control)
    });
    assert_eq!(owner.recv_timeout(LIMIT), Ok(false));
    session.unwrap().control().interrupt(Reason::Escape);
    assert_eq!(next.recv_timeout(LIMIT), Ok(Interruption::Escape));

    for _ in 0..500 {
        let (heard, next) = mpsc::channel();
        let tell: OnInterrupt = Arc::new(move |why| heard.send(why).unwrap());
        let armed = Session::watched_by(tell, |_, ready| {
            ready.send(()).unwrap();
            Reason::Escape
        });
        match armed {
            Ok(_session) => assert_eq!(next.recv_timeout(LIMIT), Ok(Interruption::Escape)),
            Err(why) => assert_eq!(why, Interruption::Escape),
        }
        let again = next.recv_timeout(LIMIT);
        assert_eq!(again, Err(mpsc::RecvTimeoutError::Disconnected));
    }
}

#[test]
fn held_input_is_activity_and_an_unavailable_monitor_is_a_loss() {
    let why = Refusal::InputBusy.interruption();
    assert_eq!(why, Interruption::Activity);
    let why = Refusal::MonitoringUnavailable.interruption();
    assert_eq!(why, Interruption::Lost);
}

fn until_stopped(control: &Control) -> Reason {
    while !matches!(control.phase(), Phase::Stopped(_)) {
        std::thread::sleep(Duration::from_millis(1));
    }
    Reason::MonitorLost
}

#[test]
fn held_input_is_released_before_a_resume_can_finish() {
    let session = Session::start().unwrap();
    let epoch = session.epoch().unwrap();
    let (finish, wait) = mpsc::channel::<()>();
    let held = epoch
        .press(|| (), move || wait.recv_timeout(LIMIT).unwrap())
        .unwrap();
    session.control().pause();
    assert!(!session.ready(session.mark()));
    finish.send(()).unwrap();
    assert!(session.control().wait_idle(LIMIT));
    assert!(session.ready(session.mark()));
    drop(held);
}
