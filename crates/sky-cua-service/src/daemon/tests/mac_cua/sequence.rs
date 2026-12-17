use super::*;
use crate::daemon::sequence::SequenceWatch;
use sky_cua_platform::model::{
    MacEffectOutcome, MacEffectReceipt, MacSequenceDispatch, MacSequenceReceipt,
    MacSequenceStop as Stop, ObservationAuthority, ObservationDisplay, ObservationMark,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug, Clone, Copy)]
pub(super) enum Fault {
    None,
    Permission,
    WaitBeforeThird,
    WaitAfterThird,
    /// Returns its proof normally, but only once the deadline has passed.
    ProvenLate,
    Unknown,
    StaleEvidence,
    NoReadback,
    BadCounts,
    Contradiction,
    Pending,
    /// Fails step 0 with `Unknown` after dispatch (leaving `verified` empty).
    FirstUnknown,
    /// Waits during step 0 until cancelled after dispatch (leaving `verified` empty).
    WaitAfterFirst,
    /// Changes what the observation depends on after this many presses.
    Lose(usize, fn(&mut ObservationMark)),
}

/// Only `Lose` gives the observation a mark to check.
pub(super) fn mark(backend: &WindowBackend) -> Option<ObservationMark> {
    let Some(Fault::Lose(after, change)) = backend.fault else {
        return None;
    };
    let frame = fake_window().bounds.unwrap();
    let mut mark = ObservationMark {
        service: 1,
        authority: ObservationAuthority {
            epoch: 0,
            accessibility: true,
        },
        pid: 42,
        started_at: 7,
        window_id: 34,
        frame,
        focused: true,
        surfaces: vec![],
        displays: vec![ObservationDisplay {
            display_id: "1".into(),
            frame: None,
            scale: Some(2.0),
        }],
        repaint: None,
    };
    if backend.writes.load(Ordering::SeqCst) >= after {
        change(&mut mark);
    }
    Some(mark)
}

pub(super) fn controls() -> Vec<ElementNode> {
    ["North", "South", "East", "West"]
        .iter()
        .enumerate()
        .map(|(i, name)| {
            serde_json::from_value(json!({
                "element_index":i,"role":"button","name":name,"backend_ref":format!("ref-{i}"),
                "state_flags":["enabled"],"semantic_actions":["click"],
                "bounds":{"x":5,"y":1,"width":3,"height":3,"space":"stream_pixels"}
            }))
            .unwrap()
        })
        .collect()
}

pub(super) async fn dispatch(
    backend: &WindowBackend,
    dispatch: MacSequenceDispatch<'_>,
    cancel: CuaCancellation,
) -> Result<MacEffectReceipt, BackendError> {
    let pos = dispatch.position;
    assert!(!dispatch.plan.background_only);
    assert_eq!(dispatch.snapshot.snapshot_id, dispatch.plan.snapshot_id);
    assert_eq!(dispatch.plan.steps[pos].element_index, [0, 3, 1, 2][pos]);
    let fault = match (pos, backend.fault.unwrap()) {
        (0, fault @ (Fault::FirstUnknown | Fault::WaitAfterFirst)) => fault,
        (2, fault) if !matches!(fault, Fault::FirstUnknown | Fault::WaitAfterFirst) => fault,
        _ => Fault::None,
    };
    if matches!(fault, Fault::WaitBeforeThird) {
        backend.down.notify_one();
        cancel.cancelled().await;
    }
    if cancel.is_cancelled() || matches!(fault, Fault::Permission) {
        return Err(BackendError::new(
            BackendErrorCode::PermissionRequired,
            "refused",
        ));
    }
    assert_eq!(backend.writes.fetch_add(1, Ordering::SeqCst), pos);
    let mut effect = MacEffectReceipt {
        outcome: MacEffectOutcome::Verified,
        possible_write: true,
        revision: pos as u64 + 1,
        reads: 1,
        fallback_reads: 0,
    };
    match fault {
        Fault::WaitAfterThird | Fault::WaitAfterFirst => {
            backend.down.notify_one();
            cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
            backend.releases.fetch_add(1, Ordering::SeqCst);
        }
        Fault::ProvenLate => {
            // Blocking keeps the caller from seeing the deadline first.
            let now = std::time::Instant::now();
            std::thread::sleep(dispatch.deadline.saturating_duration_since(now));
            assert!(!cancel.is_cancelled());
        }
        Fault::Unknown | Fault::FirstUnknown => {
            return Err(BackendError::new(
                BackendErrorCode::CuaActionOutcomeUnknown,
                "lost",
            ));
        }
        Fault::StaleEvidence => effect.revision = 2,
        Fault::NoReadback => effect.reads = 0,
        Fault::BadCounts => effect.fallback_reads = 2,
        Fault::Contradiction => effect.possible_write = false,
        Fault::Pending => effect.outcome = MacEffectOutcome::Pending,
        _ => {}
    }
    Ok(effect)
}

async fn setup_backend(
    backend: WindowBackend,
) -> (WindowBackend, Arc<ServiceDaemon>, serde_json::Value) {
    let daemon = Arc::new(backend.daemon());
    let mut observation = capture();
    let ServiceRequest::MacAppShot { flags, .. } = &mut observation else {
        unreachable!()
    };
    flags.include_ax_text = true;
    let ServiceResponse::AppShotCapture { result } = daemon.handle(observation).await else {
        panic!("test capture")
    };
    let shot = result.appshot.unwrap();
    let mut fixture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../sky-cua-platform/tests/fixtures/mac-sequence-v1.json"
    ))
    .unwrap();
    let frame = &mut fixture["request"];
    frame["plan"]["snapshot_id"] = json!(shot.action_snapshot.snapshot_id);
    frame["context"]["appshot_id"] = json!(shot.appshot_id);
    frame["plan"]["deadline_unix_ms"] = json!(chrono::Utc::now().timestamp_millis() + 4000);
    (backend, daemon, frame.take())
}

async fn setup(fault: Fault) -> (WindowBackend, Arc<ServiceDaemon>, serde_json::Value) {
    setup_backend(WindowBackend {
        fault: Some(fault),
        ..WindowBackend::new()
    })
    .await
}

fn receipt(reply: ServiceResponse) -> MacSequenceReceipt {
    let ServiceResponse::MacSequence { receipt, .. } = reply else {
        panic!("{reply:?}")
    };
    receipt
}

#[tokio::test]
async fn sequence_grounds_the_last_step_before_the_first_and_never_relaxes_strict() {
    let (backend, daemon, frame) = setup(Fault::None).await;
    for (field, value) in [
        ("/context/session_id", json!("foreign")),
        ("/context/appshot_id", json!("foreign")),
        ("/plan/snapshot_id", json!("foreign")),
        ("/plan/window/pid", json!(43)),
        ("/plan/window/window_id", json!("35")),
        ("/plan/reversible_presses/2", json!("Excluded")),
        ("/plan/steps/3/element_index", json!(80)),
        ("/plan/steps/0/effect/expected", json!("Fake window")),
        ("/plan/background_only", json!(true)),
    ] {
        let mut bad = frame.clone();
        *bad.pointer_mut(field).unwrap() = value;
        if field == "/plan/background_only" {
            assert!(!request_should_hold_presence(&request(&bad)));
        }
        let r = receipt(daemon.handle(request(&bad)).await);
        assert_eq!(r.stop, Stop::Refused, "{field}");
        assert_eq!(r.skipped, [11, 12, 13, 14]);
    }
    observe(&daemon).await;
    assert_eq!(
        receipt(daemon.handle(request(&frame)).await).stop,
        Stop::Refused
    );
    assert_eq!(backend.writes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sequence_requires_new_readback_and_never_retries_uncertain_steps() {
    for fault in [
        Fault::Permission,
        Fault::Pending,
        Fault::StaleEvidence,
        Fault::NoReadback,
        Fault::BadCounts,
        Fault::Contradiction,
        Fault::Unknown,
        Fault::WaitAfterThird,
        Fault::ProvenLate,
    ] {
        let (backend, daemon, mut frame) = setup(fault).await;
        if matches!(fault, Fault::WaitAfterThird | Fault::ProvenLate) {
            frame["context"]["deadline_ms"] = json!(100);
        }
        let r = receipt(daemon.handle(request(&frame)).await);
        let refused = matches!(fault, Fault::Permission);
        assert_eq!(
            r.stop,
            if refused {
                Stop::Refused
            } else {
                Stop::Unknown
            },
            "{fault:?}"
        );
        assert_eq!(r.revision, Some(2));
        assert_eq!(
            r.verified.iter().map(|e| e.id).collect::<Vec<_>>(),
            [11, 12]
        );
        assert_eq!(r.last_possible_write, Some(if refused { 12 } else { 13 }));
        assert_eq!(r.skipped, if refused { vec![13, 14] } else { vec![14] });
        assert_eq!(
            receipt(daemon.handle(request(&frame)).await).stop,
            Stop::Refused
        );
        assert_eq!(
            backend.writes.load(Ordering::SeqCst),
            if refused { 2 } else { 3 }
        );
        assert_eq!(
            backend.releases.load(Ordering::SeqCst),
            usize::from(matches!(fault, Fault::WaitAfterThird))
        );
        assert!(daemon.desktop_lane.try_lock().is_ok());
    }
}

#[tokio::test]
async fn sequence_checks_the_observation_before_every_press() {
    let restarted: fn(&mut ObservationMark) = |m| m.service += 1;
    let regranted: fn(&mut ObservationMark) = |m| m.authority.epoch += 2;
    let replaced: fn(&mut ObservationMark) = |m| m.started_at += 1;
    let unplugged: fn(&mut ObservationMark) = |m| m.displays.clear();
    for lose in [restarted, regranted, replaced, unplugged] {
        // After the fourth press there is nothing left to refuse.
        for after in 1..=4 {
            let (backend, daemon, frame) = setup(Fault::Lose(after, lose)).await;
            let before = backend.samples.load(Ordering::SeqCst);
            let r = receipt(daemon.handle(request(&frame)).await);
            let ids = [11, 12, 13, 14];
            assert_eq!(
                r.stop,
                if after == 4 {
                    Stop::Complete
                } else {
                    Stop::Refused
                }
            );
            let verified: Vec<_> = r.verified.iter().map(|e| e.id).collect();
            assert_eq!(verified, ids[..after]);
            assert_eq!(r.last_possible_write, Some(ids[after - 1]));
            assert_eq!(r.skipped, ids[after..]);
            assert_eq!(r.revision, Some(after as u64));
            assert_eq!(
                backend.samples.load(Ordering::SeqCst) - before,
                (after + 1).min(4)
            );
            assert_eq!(
                backend.drains.load(Ordering::SeqCst),
                usize::from(after < 4),
                "early stop between steps must drain pending native presses"
            );

            // The observation was used up, so nothing can press again.
            let again = receipt(daemon.handle(request(&frame)).await);
            assert_eq!(again.stop, Stop::Refused);
            assert_eq!(again.skipped, ids);
            assert_eq!(backend.writes.load(Ordering::SeqCst), after);
            assert!(daemon.desktop_lane.try_lock().is_ok());
        }
    }
}

#[tokio::test]
async fn sequence_queued_deadline_and_cancel_after_two_leave_exact_prefix() {
    let (backend, daemon, mut frame) = setup(Fault::WaitBeforeThird).await;
    let lane = daemon.desktop_lane.lock().await;
    frame["context"]["deadline_ms"] = json!(15);
    assert_eq!(
        receipt(daemon.handle(request(&frame)).await).stop,
        Stop::Deadline
    );
    drop(lane);
    frame["context"]["deadline_ms"] = json!(3000);
    let ServiceRequest::MacSequence { context, plan } = request(&frame) else {
        unreachable!()
    };
    let (tx, mut rx) =
        tokio::sync::mpsc::channel::<sky_cua_platform::model::MacSequenceEvidence>(4);
    let cancel = async {
        for id in [11, 12] {
            assert_eq!(rx.recv().await.unwrap().id, id);
        }
        tokio::time::timeout(Duration::from_secs(2), backend.down.notified())
            .await
            .unwrap();
        daemon
            .handle(ServiceRequest::CancelTurn {
                session_id: "ours".into(),
                turn_id: "act".into(),
                reason: "stop".into(),
            })
            .await
    };
    let watch = SequenceWatch {
        progress: &tx,
        superseded: &CuaCancellation::new(),
    };
    let work = daemon.run_sequence(context, &plan, CuaCancellation::new(), Some(watch));
    let (response, _) =
        tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(work, cancel) })
            .await
            .unwrap();
    let r = receipt(response);
    assert_eq!(r.stop, Stop::Cancelled);
    assert_eq!(r.skipped, [13, 14]);
    assert_eq!(r.last_possible_write, Some(12));
    assert_eq!(backend.writes.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn sequence_socket_loss_during_write_or_during_final_reply_cannot_replay() {
    for fault in [Fault::WaitAfterThird, Fault::None] {
        let (backend, daemon, mut frame) = setup(fault).await;
        let (mut client, server) = tokio::io::duplex(64);
        let task = tokio::spawn(crate::ipc_server::handle_stream(server, daemon.clone()));
        client
            .write_all(format!("{frame}\n").as_bytes())
            .await
            .unwrap();
        if matches!(fault, Fault::None) {
            assert_eq!(client.read_u8().await.unwrap(), b'{');
        } else {
            tokio::time::timeout(Duration::from_secs(2), backend.down.notified())
                .await
                .unwrap();
        }
        drop(client);
        let _ = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            receipt(daemon.handle(request(&frame)).await).stop,
            Stop::Refused
        );
        frame["context"]["turn_id"] = json!("renewed");
        assert_eq!(
            receipt(daemon.handle(request(&frame)).await).stop,
            Stop::Refused
        );
        assert_eq!(
            backend.writes.load(Ordering::SeqCst),
            if matches!(fault, Fault::None) { 4 } else { 3 }
        );
        assert!(daemon.cua_cancellations.lock().unwrap().is_empty());
        assert!(daemon.desktop_lane.try_lock().is_ok());
    }
}

#[tokio::test]
async fn sequence_dropped_progress_reader_stops_a_waiting_dispatch() {
    let (backend, daemon, frame) = setup(Fault::WaitBeforeThird).await;
    let ServiceRequest::MacSequence { context, plan } = request(&frame) else {
        unreachable!()
    };
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let watch = SequenceWatch {
        progress: &tx,
        superseded: &CuaCancellation::new(),
    };
    let work = daemon.run_sequence(context, &plan, CuaCancellation::new(), Some(watch));
    let lost = async {
        backend.down.notified().await;
        drop(rx);
    };
    let (response, ()) =
        tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(work, lost) })
            .await
            .unwrap();
    let r = receipt(response);
    assert_eq!(r.stop, Stop::Cancelled);
    assert_eq!(r.skipped, [13, 14]);
    assert_eq!(backend.writes.load(Ordering::SeqCst), 2);
    assert!(daemon.desktop_lane.try_lock().is_ok());
}

#[tokio::test]
async fn sequence_requires_original_authority_and_latest_observation_at_each_boundary() {
    let (backend, daemon, frame) = setup(Fault::None).await;
    let ServiceRequest::MacSequence { context, plan } = request(&frame) else {
        unreachable!()
    };
    let mut authority = daemon
        .snapshots
        .lock()
        .await
        .consume_appshot(context.appshot_id.as_deref().unwrap())
        .unwrap();
    assert!(daemon.sequence_current(&context, &plan, &authority).await);
    authority.action_snapshot.session_id = Some("foreign".into());
    assert!(!daemon.sequence_current(&context, &plan, &authority).await);
    authority.action_snapshot.session_id = Some(context.session_id.clone());
    authority.coverage.projection_truncated = true;
    assert!(!daemon.sequence_current(&context, &plan, &authority).await);
    authority.coverage.projection_truncated = false;
    daemon.snapshots.lock().await.store(backend.image());
    assert!(!daemon.sequence_current(&context, &plan, &authority).await);
}

#[tokio::test]
async fn sequence_step_zero_unknown_or_cancel_still_drains_in_flight_presses() {
    for fault in [Fault::FirstUnknown, Fault::WaitAfterFirst] {
        let (backend, daemon, mut frame) = setup(fault).await;
        if matches!(fault, Fault::WaitAfterFirst) {
            frame["context"]["deadline_ms"] = json!(80);
        }
        let r = receipt(daemon.handle(request(&frame)).await);
        assert_eq!(r.stop, Stop::Unknown, "{fault:?}");
        assert!(r.verified.is_empty(), "{fault:?}");
        assert_eq!(r.last_possible_write, Some(11), "{fault:?}");
        assert_eq!(r.skipped, [12, 13, 14], "{fault:?}");
        assert_eq!(
            backend.drains.load(Ordering::SeqCst),
            1,
            "step-0 post-dispatch exit must drain in-flight native presses ({fault:?})"
        );
        assert!(daemon.desktop_lane.try_lock().is_ok());
    }
}

#[tokio::test]
async fn sequence_failed_drain_after_early_refusal_surfaces_as_unknown() {
    let unplugged: fn(&mut ObservationMark) = |m| m.displays.clear();
    let (backend, daemon, frame) = setup_backend(WindowBackend {
        fault: Some(Fault::Lose(2, unplugged)),
        drain_error: true,
        ..WindowBackend::new()
    })
    .await;

    let r = receipt(daemon.handle(request(&frame)).await);
    assert_eq!(
        r.stop,
        Stop::Unknown,
        "failed drain_sequence must fail closed to Stop::Unknown instead of Stop::Refused"
    );
    assert_eq!(backend.drains.load(Ordering::SeqCst), 1);
    assert_eq!(r.last_possible_write, Some(12));
    assert_eq!(r.skipped, [13, 14]);
}
