//! Run only through "just verify-macos-smokes takeover".
use super::*;
use crate::{keymap::vk, windows};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{
    CGEvent, CGEventFlags as Flags, CGEventSource as Source, CGEventSourceStateID as SourceId,
    CGEventTapLocation, CGEventType as Kind, CGMouseButton, CGScrollEventUnit,
};
use std::thread;

const LIMIT: Duration = Duration::from_secs(1);

#[test]
#[ignore = "Sky Box with the synthetic Takeover AppKit fixture only"]
fn live_takeover() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let root = std::path::PathBuf::from("/Users/admin/sky-box")
        .join(std::env::var("SKY_BOX_RUN_ID").unwrap());
    assert_eq!(
        root.parent(),
        Some(std::path::Path::new("/Users/admin/sky-box"))
    );
    assert!(std::env::current_dir().unwrap().starts_with(&root));
    let config: serde_json::Value =
        serde_json::from_str(&std::env::var("TAKEOVER_TARGET").unwrap()).unwrap();
    let pid = config["pid"].as_i64().unwrap() as i32;
    let point = CGPoint {
        x: config["x"].as_f64().unwrap(),
        y: config["y"].as_f64().unwrap(),
    };
    let source = Source::new(SourceId::HIDSystemState).unwrap();
    Source::set_local_events_suppression_interval(Some(&source), 0.);
    let key = |code, pressed| {
        let event = CGEvent::new_keyboard_event(Some(&source), code, pressed).unwrap();
        CGEvent::set_flags(Some(&event), Flags::empty());
        if code == vk::SHIFT {
            CGEvent::set_type(Some(&event), Kind::FlagsChanged);
            if pressed {
                CGEvent::set_flags(Some(&event), Flags::MaskShift);
            }
        }
        event
    };
    let mouse =
        |kind| CGEvent::new_mouse_event(Some(&source), kind, point, CGMouseButton::Left).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .unwrap();
    for trial in 0..60 {
        assert_eq!(
            windows::front_process_pid(),
            Some(pid),
            "before trial {trial}"
        );
        let session = Session::arm_interactive(Arc::new(|_| ()))
            .expect("requires existing listen and post access");
        let control = session.control();
        let check_front = |stage: &str| {
            let front = windows::front_process_pid();
            if front != Some(pid) {
                // Drain a pending up before failing the test. Never refocus.
                control.stop();
                let drained = control.wait_idle(LIMIT);
                panic!("focus lost {stage} in trial {trial}, drained={drained}");
            }
        };
        check_front("after arming");
        let epoch = session.epoch().unwrap();
        let signal = epoch.cancellation();
        let host = runtime.spawn(async move {
            tokio::time::timeout(LIMIT, signal.cancelled())
                .await
                .unwrap();
            Instant::now()
        });
        let text = || epoch.post_pair(&key(vk::ANSI_A, true), &key(vk::ANSI_A, false));
        // A positive control proves a second character really reaches the field.
        if trial == 0 {
            for _ in 0..2 {
                check_front("before positive control");
                assert!(text().unwrap().release(LIMIT));
                thread::sleep(Duration::from_millis(15));
            }
        }
        check_front("before down");
        let held = match trial % 3 {
            0 => text(),
            1 => epoch.post_pair(&mouse(Kind::LeftMouseDown), &mouse(Kind::LeftMouseUp)),
            _ => epoch.post_pair(&key(vk::SHIFT, true), &key(vk::SHIFT, false)),
        }
        .unwrap();
        thread::sleep(Duration::from_millis(20));
        check_front("while held");
        assert_eq!(control.phase(), Phase::Armed, "self echo at trial {trial}");
        let synthetic = trial % 2 == 1;
        let wheel =
            CGEvent::new_scroll_wheel_event2(Some(&source), CGScrollEventUnit::Line, 1, 1, 0, 0)
                .unwrap();
        let start = Instant::now();
        if synthetic {
            // Same PID and overlapping our held input, but no matching post.
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&wheel));
        } else {
            control.stop();
        }
        assert!(control.wait_idle(LIMIT));
        let released = Instant::now();
        check_front("after cleanup");
        let ack = runtime.block_on(host).unwrap();
        let (detected, hold) = control.lock().timing.unwrap();
        assert_eq!(
            control.phase(),
            if synthetic {
                Phase::Paused(Reason::Activity)
            } else {
                Phase::Stopped(Reason::HostStop)
            }
        );
        assert!(matches!(text(), Err(Refusal::Interrupted)));
        // Ordinary writer's late up must not duplicate independent cleanup.
        assert!(held.release(LIMIT));
        thread::sleep(Duration::from_millis(20));
        assert!(matches!(text(), Err(Refusal::Interrupted)));
        assert!(!Source::button_state(
            SourceId::CombinedSessionState,
            CGMouseButton::Left
        ));
        assert!(!Source::flags_state(SourceId::CombinedSessionState).contains(Flags::MaskShift));
        assert!(!Source::key_state(
            SourceId::CombinedSessionState,
            vk::ANSI_A
        ));
        check_front("after state checks");
        let ns = |time: Instant| time.duration_since(start).as_nanos() as u64;
        println!(
            "takeover {}",
            serde_json::json!({"trial":trial,"synthetic":synthetic,
            "detect":ns(detected),"hold":ns(hold),"release":ns(released),"host":ns(ack)})
        );
    }
}
