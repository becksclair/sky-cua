use super::*;
use latest::{Frame, IDLE_TIMEOUT, MAX_AGE};
use std::time::Instant;

pub(super) fn fake(ms: u64) -> Frame<Arc<u64>> {
    Frame {
        info: FrameInfo {
            scope: Scope {
                owner: ProcessGeneration {
                    pid: 7,
                    started_at_micros: 42,
                },
                window_id: 3,
                bounds: crate::coords::desktop_rect(10., 20., 100., 80.),
            },
            sequence: 0,
            generation: 1,
            display_time: Duration::from_millis(ms),
            content_rect: [0., 0., 100., 80.],
            width: 200,
            height: 160,
            scale: 2.,
            status: Status::Complete,
        },
        surface: Arc::new(ms),
    }
}

#[tokio::test]
async fn validation_wait_is_active_but_abandoning_a_read_restores_idle_expiry() {
    let (reads, mut requests) = mpsc::channel(1);
    let (_finish, closed) = oneshot::channel();
    let preview = Preview {
        session: Arc::new(Session {
            scope: fake(1).info.scope,
            generation: 1,
            latest: Mutex::new(Latest::new(now())),
            received: tokio::sync::Notify::new(),
            revoked: CuaCancellation::new(),
            stop: CuaCancellation::new(),
        }),
        reads,
        closed,
    };
    let later = || now() + IDLE_TIMEOUT + Duration::from_millis(500);
    {
        let verifying = preview.verify();
        tokio::pin!(verifying);
        let pending = tokio::select! {
            result = &mut verifying => panic!("unexpected early result {result:?}"),
            request = requests.recv() => request.unwrap(),
        };
        assert_eq!(preview.session.slot().check(later()), Ok(()));
        assert!(!pending.is_closed());
    }
    assert_eq!(preview.session.slot().check(later()), Err(Status::Expired));
}

#[test]
fn validation_is_bounded_and_cannot_restart_an_expired_share() {
    let mut slot = Latest::<()>::new(Duration::ZERO);
    slot.begin_validation(Duration::ZERO).unwrap();
    assert_eq!(slot.check(IDLE_TIMEOUT), Ok(()));
    assert_eq!(slot.check(latest::VALIDATION_TIMEOUT), Err(Status::Busy));
    slot.idle(latest::VALIDATION_TIMEOUT);
    assert_eq!(slot.check(latest::VALIDATION_TIMEOUT), Err(Status::Busy));

    let mut slot = Latest::<()>::new(Duration::ZERO);
    assert_eq!(slot.begin_validation(IDLE_TIMEOUT), Err(Status::Expired));
}

#[test]
fn slow_consumer_pins_one_surface_and_never_queues() {
    let mut slot = Latest::new(Duration::ZERO);
    let at = Duration::from_millis;
    slot.push(fake(1), at(1));
    let held = slot.read(at(1)).unwrap();
    let mut previous = std::sync::Weak::new();
    for ms in 2..=4000 {
        let next = fake(ms);
        let surface = Arc::downgrade(&next.surface);
        slot.push(next, at(ms));
        assert!(previous.upgrade().is_none());
        previous = surface;
    }
    assert_eq!(slot.dropped, 3998);
    assert_eq!(*held.surface, 1);
    assert_eq!(slot.read(at(4000)).unwrap().info.sequence, 4000);
    slot.invalidate(Status::Stopped);
    assert!(previous.upgrade().is_none());
}

#[test]
fn idle_does_not_refresh_and_late_buffers_cannot_rewind() {
    let mut slot = Latest::new(Duration::ZERO);
    let at = Duration::from_millis;
    slot.push(fake(10), at(10));
    slot.push(fake(9), at(11));
    slot.push(fake(100), at(12));
    slot.invalidate(Status::Idle);
    let idle = slot.read(at(13)).unwrap();
    assert_eq!(idle.info.status, Status::Idle);
    assert_eq!(*idle.surface, 10);
    assert_eq!(slot.read(at(11) + MAX_AGE).err(), Some(Status::Stale));
    slot.push(fake(12), at(300));
    assert_eq!(slot.read(at(300)).err(), Some(Status::Stale));
    slot.push(fake(301), at(301));
    slot.invalidate(Status::Incomplete);
    slot.push(fake(300), at(302));
    assert_eq!(slot.read(at(302)).err(), Some(Status::Incomplete));
    slot.push(fake(303), at(303));
    assert_eq!(*slot.read(at(303)).unwrap().surface, 303);
    slot.push(fake(6000), at(6000));
    assert_eq!(slot.read(at(6000)).err(), Some(Status::Expired));
}

#[test]
fn recovery_drops_in_flight_and_late_presentations_from_a_busy_lane() {
    let at = Duration::from_millis;
    let mut slot = Latest::new(at(1));
    slot.push(fake(2), at(2));
    let before = slot.invalidations;
    slot.invalidate(Status::Incomplete);
    slot.push(fake(3), at(3));
    slot.validated_again(at(5));
    assert_ne!(before, slot.invalidations);
    for ms in [4, 5] {
        slot.push(fake(ms), at(6));
        assert_eq!(slot.read(at(6)).err(), Some(Status::Incomplete));
    }
    slot.push(fake(6), at(7));
    assert_eq!(*slot.read(at(7)).unwrap().surface, 6);
}

#[test]
fn only_an_unpainted_recovery_allows_one_refresh() {
    let at = Duration::from_millis;
    let mut slot = Latest::new(at(1));
    slot.invalidate(Status::Idle);
    assert!(!slot.take_refresh());
    slot.validated_again(at(2));
    slot.invalidate(Status::Idle);
    assert!(!slot.take_refresh(), "no waiting reader");
    slot.begin_validation(at(3)).unwrap();
    assert!(slot.take_refresh());
    assert!(!slot.take_refresh());
    slot.push(fake(4), at(4));
    slot.push(fake(2), at(5));
    assert_eq!(*slot.read(at(5)).unwrap().surface, 4);

    slot.validated_again(at(6));
    slot.push(fake(7), at(7));
    assert!(!slot.take_refresh());
    for status in [
        Status::Incomplete,
        Status::Stale,
        Status::Blank,
        Status::Suspended,
        Status::Revoked,
        Status::Stopped,
        Status::Lost,
    ] {
        let mut slot = Latest::<()>::new(at(1));
        slot.begin_validation(at(1)).unwrap();
        slot.validated_again(at(2));
        slot.invalidate(status);
        assert!(!slot.take_refresh(), "{status:?}");
    }
}

#[test]
fn replacement_rejects_even_recent_frames_from_the_retired_stream() {
    let at = Duration::from_millis;
    let mut slot = Latest::new(at(1));
    slot.begin_validation(at(2)).unwrap();
    slot.validated_again(at(2));
    assert!(slot.take_refresh());
    slot.fence(at(4));
    for ms in [1, 2, 3, 4, 6] {
        slot.push(fake(ms), at(5));
        assert!(!slot.has_frame());
    }
    assert!(!slot.take_refresh());
    slot.push(fake(5), at(5));
    assert_eq!(*slot.read(at(5)).unwrap().surface, 5);
}

#[test]
fn retired_callbacks_cannot_publish_or_stop_the_replacement() {
    let at = Duration::from_millis;
    for terminal in [Status::Revoked, Status::Lost, Status::Stopped] {
        let mut slot = Latest::new(at(1));
        let old = slot.producer;
        slot.begin_validation(at(2)).unwrap();
        slot.validated_again(at(2));
        assert!(slot.take_refresh());
        let next = slot.producer;
        assert_ne!(old, next);

        slot.receive(old, Ok(fake(3)), at(3));
        slot.receive(old, Err(Status::Lost), at(3));
        assert!(!slot.has_frame());
        slot.fence(at(4));
        slot.receive(next, Ok(fake(5)), at(5));
        slot.receive(old, Ok(fake(6)), at(6));
        slot.receive(old, Err(Status::Stopped), at(6));
        assert_eq!(*slot.read(at(6)).unwrap().surface, 5);
        slot.invalidate(terminal);
        slot.receive(next, Ok(fake(7)), at(7));
        assert_eq!(slot.read(at(7)).err(), Some(terminal));
    }
}

#[test]
fn restart_rejects_even_recent_pre_share_presentations() {
    let at = Duration::from_millis;
    let mut slot = Latest::new(at(100));
    slot.push(fake(99), at(101));
    assert_eq!(slot.read(at(101)).err(), Some(Status::Starting));
    slot.push(fake(102), at(103));
    assert_eq!(slot.read(at(103)).unwrap().info.sequence, 1);
}

#[test]
fn revoked_grants_and_locked_or_loginwindow_console_stop_delivery() {
    let grants = permissions::PermissionStatus {
        accessibility: true,
        screen_capture: true,
        post_event: false,
    };
    assert_eq!(access(grants, true), Ok(()));
    for (denied, expected) in [
        (access(grants, false), Status::Suspended),
        (
            access(
                permissions::PermissionStatus {
                    screen_capture: false,
                    ..grants
                },
                true,
            ),
            Status::Revoked,
        ),
        (
            access(
                permissions::PermissionStatus {
                    accessibility: false,
                    ..grants
                },
                true,
            ),
            Status::Revoked,
        ),
    ] {
        let mut slot = Latest::new(Duration::ZERO);
        let at = Duration::from_millis;
        slot.push(fake(1), at(1));
        slot.invalidate(denied.unwrap_err());
        slot.push(fake(2), at(2));
        assert_eq!(slot.read(at(2)).err(), Some(expected));
    }
}

#[test]
fn terminal_fault_drops_pixels_and_late_callbacks_cannot_restart() {
    for fault in [Status::Blank, Status::Lost, Status::Stopped] {
        let mut slot = Latest::new(Duration::ZERO);
        let frame = fake(1);
        let surface = Arc::downgrade(&frame.surface);
        slot.push(frame, Duration::from_millis(1));
        slot.invalidate(fault);
        assert!(surface.upgrade().is_none());
        slot.push(fake(2), Duration::from_millis(2));
        assert_eq!(slot.read(IDLE_TIMEOUT).err(), Some(fault));
    }
}

// The independent #132 stage encodes a 20 Hz tick and its checksum. A
// differently coloured cover overlaps the right side, the agent the left.
fn decode(info: &FrameInfo, pixels: Pixels<'_>) -> (u64, u64, u16) {
    let scale = info.scale as usize;
    let pixel = |x: usize, y: usize| {
        let i = x * scale * 4;
        &pixels.row(y * scale).unwrap()[i..i + 3]
    };
    let plain = pixel(230, 640);
    assert!(
        plain[1] > 110 && plain[0] < 115 && plain[2] < 60,
        "{plain:?}"
    );
    for y in 600..700 {
        for x in 90..190 {
            assert_eq!(pixel(x, y), plain, "cursor at {x},{y}");
        }
    }
    assert_eq!(pixel(1100, 650), plain, "cover");
    let mut bits = 0_u32;
    for index in 0..24 {
        let green = pixel(292 + index % 8 * 24, 622 + index / 8 * 24)[1];
        assert!(!(70..185).contains(&green));
        bits = bits << 1 | u32::from(green >= 185);
    }
    let tick = (bits >> 8) as u16;
    assert_eq!(bits as u8, (tick >> 8) as u8 ^ tick as u8 ^ 0xa5);
    (info.generation, info.sequence, tick)
}

fn inspect(info: &FrameInfo, pixels: Pixels<'_>) -> (u64, u64, u16) {
    let (_, _, tick) = decode(info, pixels);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let behind = ((now.as_millis() / 50) as u16).wrapping_sub(tick);
    assert!(behind <= 6, "marker behind by {behind} ticks");
    (info.generation, info.sequence, tick)
}

pub(super) fn usage() -> (u64, u64) {
    // SAFETY: kernel writes the complete process statistics on success.
    unsafe {
        let mut info = std::mem::zeroed::<libc::proc_taskinfo>();
        let size = std::mem::size_of_val(&info) as i32;
        assert_eq!(
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                std::ptr::from_mut(&mut info).cast(),
                size
            ),
            size
        );
        let mut cpu = std::mem::zeroed::<libc::timespec>();
        assert_eq!(
            libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut cpu),
            0
        );
        (
            cpu.tv_sec as u64 * 1_000_000_000 + cpu.tv_nsec as u64,
            info.pti_resident_size,
        )
    }
}

pub(super) async fn stage(operation: &str) {
    let command = std::path::PathBuf::from(std::env::var("PREVIEW_WITHDRAW").unwrap());
    std::fs::write(&command, operation).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while command.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

// The guest probe holds the worker here only after native stop completed.
type Handoff = (oneshot::Sender<()>, oneshot::Receiver<()>);
static HANDOFF: Mutex<Option<Handoff>> = Mutex::new(None);

pub(super) async fn handoff() {
    let gate = HANDOFF.lock().unwrap().take();
    if let Some((stopped, resume)) = gate {
        stopped.send(()).unwrap();
        let _ = resume.await;
    }
}

pub(super) async fn released() {
    tokio::time::timeout(Duration::from_secs(3), async {
        while STREAMS.available_permits() != 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("all native delegates released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Sky Box preview fixture only"]
async fn live_preview_scope() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let id: u32 = std::env::var("PREVIEW_WINDOW").unwrap().parse().unwrap();
    let pid: u32 = std::env::var("PREVIEW_PID").unwrap().parse().unwrap();
    let target = windows::candidates()
        .into_iter()
        .find(|w| {
            w.window_id == id
                && w.pid == pid as i32
                && w.title.as_deref() == Some("Exclusion stage")
        })
        .unwrap();
    let scope = Scope {
        owner: process_generation(pid).unwrap(),
        window_id: id,
        bounds: target.bounds,
    };
    let backend = MacosDesktopBackend::new();
    let mut wrong = scope.clone();
    wrong.owner.started_at_micros += 1;
    assert!(matches!(
        backend.start_preview(wrong, CuaCancellation::new()).await,
        Err(Status::Lost)
    ));
    let revoked = CuaCancellation::new();
    revoked.cancel();
    assert!(matches!(
        backend.start_preview(scope.clone(), revoked).await,
        Err(Status::Revoked)
    ));
    let baseline = usage();
    let mut one_shot_us = vec![];
    for _ in 0..24 {
        let start = Instant::now();
        let image = sck::capture_window(id, pid as i32).await.unwrap();
        one_shot_us.push(start.elapsed().as_micros());
        assert_eq!(image.logical_rect, scope.bounds);
    }
    let after_shots = usage();
    let revoked = CuaCancellation::new();
    let start = Instant::now();
    let mut preview = backend
        .start_preview(scope.clone(), revoked.clone())
        .await
        .unwrap();
    let mut ages_us = vec![];
    let mut access_us = vec![];
    let mut inspect_us = vec![];
    let mut finish_us = vec![];
    let mut reads_us = vec![];
    let mut ticks = vec![];
    let mut first_us = Vec::new();
    let mut generation = 0;
    let mut previous = 0;
    while ticks.len() < 60 {
        assert!(start.elapsed() < Duration::from_secs(12));
        let read = Instant::now();
        match preview
            .read(|info, pixels| {
                assert_eq!(info.scope, scope);
                let access = read.elapsed();
                let sample = inspect(info, pixels);
                (sample, info.age(), access, read.elapsed())
            })
            .await
        {
            Ok(((current, sequence, tick), age, access, inspected)) if sequence > previous => {
                let elapsed = read.elapsed();
                access_us.push(access.as_micros());
                inspect_us.push((inspected - access).as_micros());
                finish_us.push((elapsed - inspected).as_micros());
                if first_us.is_empty() {
                    first_us.push(start.elapsed().as_micros());
                }
                generation = current;
                previous = sequence;
                ticks.push(tick);
                ages_us.push(age.as_micros());
                reads_us.push(elapsed.as_micros());
                // Capture only the synthetic strip while this stream is active,
                // before changing geometry or opening any sheet.
                if matches!(ticks.len(), 1 | 30 | 60) {
                    let dir = std::path::PathBuf::from(std::env::var("PREVIEW_EVIDENCE").unwrap());
                    assert!(
                        std::process::Command::new("/usr/sbin/screencapture")
                            .args(["-x", "-R0,580,1200,140"])
                            .arg(dir.join(format!("sample-{}.png", ticks.len())))
                            .status()
                            .unwrap()
                            .success()
                    );
                }
            }
            Err(status) if status.terminal() => panic!("stream {status:?}"),
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let after_stream = usage();
    eprintln!(
        "{} distinct samples, {} marker changes",
        ticks.len(),
        ticks.windows(2).filter(|p| p[0] != p[1]).count()
    );
    let elapsed_us = start.elapsed().as_micros();
    // Make the borrowed frame unambiguously too old even on a fast guest.
    let mut consumed = false;
    let stale = preview
        .read(|_, _| {
            consumed = true;
            std::thread::sleep(MAX_AGE + Duration::from_millis(50));
        })
        .await;
    assert!(consumed);
    assert_eq!(stale, Err(Status::Stale));
    let peak = native::PEAK_HANDLES.load(Ordering::Relaxed);
    assert!((2..=3).contains(&peak));
    assert!(ticks.windows(2).filter(|p| p[0] != p[1]).count() > 40);
    let (frames, dropped) = preview.counts();
    let result = preview
        .read(|_, _| {
            revoked.cancel();
            std::thread::sleep(Duration::from_millis(100));
            42
        })
        .await;
    assert_eq!(result, Err(Status::Revoked));
    assert_eq!(
        preview.read(|_, _| panic!("late delivery")).await,
        Err(Status::Revoked)
    );
    preview.stop().await.unwrap();
    released().await;
    let after_stop = usage();
    for _ in 1..10 {
        let start = Instant::now();
        let mut next = backend
            .start_preview(scope.clone(), CuaCancellation::new())
            .await
            .unwrap();
        loop {
            assert!(start.elapsed() < Duration::from_secs(2));
            match next.read(inspect).await {
                Ok((current, _, _)) => {
                    first_us.push(start.elapsed().as_micros());
                    assert!(current > generation);
                    generation = current;
                    break;
                }
                Err(status) if status.terminal() => panic!("restart {status:?}"),
                _ => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
        next.stop().await.unwrap();
        released().await;
    }
    eprintln!(
        "{}",
        serde_json::json!({ "first_us": first_us, "age_us": ages_us, "read_us": reads_us, "ticks":ticks,
        "access_us":access_us,"inspect_us":inspect_us,"finish_us":finish_us,
        "frames":frames,"dropped":dropped,"peak_retained":peak,"elapsed_us":elapsed_us,"one_shot_us":one_shot_us,
        "cpu_ns_rss_bytes":[baseline, after_shots, after_stream, after_stop] })
    );
    let mut next = backend
        .start_preview(scope.clone(), CuaCancellation::new())
        .await
        .unwrap();
    let (new_generation, _, tick) = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match next.read(inspect).await {
                Ok(value) => break value,
                Err(status) if status.terminal() => panic!("restart {status:?}"),
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .unwrap();
    assert_ne!(generation, new_generation);
    assert_ne!(Some(&tick), ticks.last());
    let busy = backend.ax.hold_preview_lane(pid as i32, 650).await;
    let held = now();
    let wait = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        next.read(|info, _| {
            assert!(
                wait.elapsed() >= Duration::from_millis(500),
                "delivered during AX pause"
            );
            assert!(info.display_time > held + Duration::from_millis(500));
            info.generation
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        result,
        Ok(new_generation),
        "an unrelated AX read must not end the share"
    );
    busy.await.unwrap();
    eprintln!("busy lane recovered after {:?}", wait.elapsed());
    let mut second = backend
        .start_preview(scope.clone(), CuaCancellation::new())
        .await
        .unwrap();
    assert!(matches!(
        backend
            .start_preview(scope.clone(), CuaCancellation::new())
            .await,
        Err(Status::Busy)
    ));
    drop(next);
    for operations in [["resize", "reset"], ["sheet", "dismiss"]] {
        if operations[0] == "sheet" {
            second = backend
                .start_preview(scope.clone(), CuaCancellation::new())
                .await
                .unwrap();
        }
        for operation in operations {
            let denied = async {
                let result = second
                    .read(|_, _| panic!("changed frame after {operation}"))
                    .await;
                assert!(result.unwrap_err().terminal());
            };
            if operation == "sheet" {
                let busy = backend.ax.hold_preview_lane(pid as i32, 650).await;
                let change = async {
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    stage(operation).await;
                    busy.await.unwrap();
                };
                tokio::time::timeout(Duration::from_secs(3), async {
                    tokio::join!(change, denied);
                })
                .await
                .unwrap();
                eprintln!("busy lane then sheet blocked delivery");
            } else {
                stage(operation).await;
                denied.await;
            }
            if matches!(operation, "sheet" | "dismiss") {
                tokio::time::sleep(Duration::from_millis(450)).await;
            }
        }
        released().await;
    }
    for withdraw in [true, false] {
        let signal = CuaCancellation::new();
        let mut reader = backend
            .start_preview(scope.clone(), signal.clone())
            .await
            .unwrap();
        let busy = backend.ax.hold_preview_lane(pid as i32, 1500).await;
        {
            let pending = reader.read(|_, _| panic!("borrowed while AX was blocked"));
            tokio::pin!(pending);
            assert!(
                tokio::time::timeout(Duration::from_millis(360), &mut pending)
                    .await
                    .is_err()
            );
            if withdraw {
                signal.cancel();
                assert_eq!(pending.await, Err(Status::Revoked));
            }
        }
        if withdraw {
            reader.stop().await.unwrap();
        } else {
            drop(reader);
        }
        released().await;
        assert!(!busy.is_finished(), "shutdown waited for the AX lane");
        busy.await.unwrap();
        eprintln!(
            "AX hold: {} released both permits before AX resumed",
            if withdraw {
                "Revoked and stopped"
            } else {
                "dropped"
            }
        );
    }
    let mut active = backend
        .start_preview(scope.clone(), CuaCancellation::new())
        .await
        .unwrap();
    let busy = backend.ax.hold_preview_lane(pid as i32, 5500).await;
    let since = now();
    let resumed = tokio::time::timeout(
        Duration::from_secs(8),
        active.read(|info, _| {
            assert!(info.display_time > since + IDLE_TIMEOUT);
            info.sequence
        }),
    )
    .await
    .unwrap();
    eprintln!("read across 5.5s AX hold: {resumed:?}");
    busy.await.unwrap();
    active.stop().await.unwrap();
    released().await;

    stage("freeze").await;
    tokio::time::sleep(Duration::from_millis(450)).await;
    let mut idle = backend
        .start_preview(scope.clone(), CuaCancellation::new())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match idle.read(decode).await {
                Ok((_, _, tick)) => {
                    assert_eq!(tick, 0xC0DE);
                    eprintln!("static window checksum verified");
                    break;
                }
                Err(status) if status.terminal() => panic!("static window {status:?}"),
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await
    .unwrap();
    let busy = backend.ax.hold_preview_lane(pid as i32, 650).await;
    let held = now();
    let frozen = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match idle
                .read(|info, pixels| {
                    assert!(info.display_time > held + Duration::from_millis(500));
                    decode(info, pixels).2
                })
                .await
            {
                Err(status) if !status.terminal() => {
                    tokio::time::sleep(Duration::from_millis(25)).await
                }
                result => break result,
            }
        }
    })
    .await;
    eprintln!("static checksum after AX hold: {frozen:?}");
    eprintln!("exact window {:?}", *native::TIMING.lock().unwrap());
    busy.await.unwrap();
    assert!(resumed.is_ok(), "an active reader expired: {resumed:?}");
    assert_eq!(frozen, Ok(Ok(0xC0DE)));
    tokio::time::sleep(IDLE_TIMEOUT + Duration::from_millis(500)).await;
    assert_eq!(idle.read(|_, _| ()).await, Err(Status::Expired));
    released().await;
    for reason in [Status::Revoked, Status::Lost] {
        let signal = CuaCancellation::new();
        let mut reader = backend
            .start_preview(scope.clone(), signal.clone())
            .await
            .unwrap();
        let (stopped, retired) = oneshot::channel();
        let (resume, gate) = oneshot::channel();
        *HANDOFF.lock().unwrap() = Some((stopped, gate));
        let busy = backend.ax.hold_preview_lane(pid as i32, 650).await;
        let change = async {
            retired.await.unwrap();
            if reason == Status::Revoked {
                signal.cancel();
                released().await;
            } else {
                stage("sheet").await;
                tokio::time::sleep(Duration::from_millis(450)).await;
                resume.send(()).unwrap();
            }
        };
        let denied = reader.read(|_, _| panic!("borrowed after handoff scope loss"));
        let (result, ()) = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(denied, change)
        })
        .await
        .unwrap();
        assert_eq!(result, Err(reason));
        busy.await.unwrap();
        released().await;
        eprintln!("retired stream: {reason:?} with zero pixels and both permits released");
        if reason == Status::Lost {
            stage("dismiss").await;
            tokio::time::sleep(Duration::from_millis(450)).await;
        }
    }
    stage("resume").await;
}

/// The screenshot that confirms an observation must show every change made
/// before it was requested. `fence.py` supplies the window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Sky Box fence fixture only"]
async fn live_preview_sample() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let id: u32 = std::env::var("FENCE_WINDOW").unwrap().parse().unwrap();
    let pid: u32 = std::env::var("FENCE_PID").unwrap().parse().unwrap();
    let command = std::path::PathBuf::from(std::env::var("FENCE_COMMAND").unwrap());
    let target = windows::candidates()
        .into_iter()
        .find(|w| w.window_id == id && w.pid == pid as i32)
        .unwrap();
    let scope = Scope {
        owner: process_generation(pid).unwrap(),
        window_id: id,
        bounds: target.bounds,
    };
    let backend = MacosDesktopBackend::new();
    let mut preview = backend
        .start_preview(scope.clone(), CuaCancellation::new())
        .await
        .unwrap();
    // A window repaints for a moment after its first capture.
    for _ in 0..40 {
        let _ = preview.read(|_, _| ()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let mut rows = vec![];
    for _ in 0..30 {
        let _ = preview.read(|_, _| ()).await;
        let witness = backend
            .previews
            .find(scope.owner, id, &scope.bounds)
            .unwrap();
        let before = witness.repaint().unwrap();
        let staged = command.with_extension("next");
        std::fs::write(&staged, "pixels").unwrap();
        std::fs::rename(&staged, &command).unwrap();
        while command.exists() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let start = Instant::now();
        let matched = witness.sample().await;
        rows.push(serde_json::json!({
            "ms": start.elapsed().as_secs_f64() * 1000.0,
            "before": before,
            "matched": matched.map(|matched| matched.repaint),
        }));
    }
    println!("SAMPLES {}", serde_json::json!(rows));
}
