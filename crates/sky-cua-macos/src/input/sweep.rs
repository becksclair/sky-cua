//! Built only into the isolated nextest archive. The driver fixes the
//! recipient and selects one variable per batch. No product speed switch.
use std::cell::{Cell, RefCell};

use super::*;
use crate::windows;
use serde_json::{Value, json};
use window_events::{Activation, WindowAddress};

thread_local! {
    static TRIAL: RefCell<Option<(String, Duration)>> = const { RefCell::new(None) };
    static POSTS: RefCell<Vec<(u32, u64)>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn override_gap(name: &str) -> Option<Duration> {
    TRIAL.with_borrow(|trial| trial.as_ref().filter(|(k, _)| k == name).map(|p| p.1))
}

fn now() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid clock id and writable timespec.
    assert_eq!(
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) },
        0
    );
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

pub(super) fn posted(event: &CGEvent) {
    POSTS.with_borrow_mut(|posts| posts.push((CGEvent::r#type(Some(event)).0, now())));
}

#[test]
#[ignore = "Sky Box synthetic fixtures only"]
fn live_native_timing() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let args: Value = serde_json::from_str(&std::env::var("NATIVE_TRIAL").unwrap()).unwrap();
    let pid = args["pid"].as_i64().unwrap() as i32;
    let id = args["id"].as_u64().unwrap() as u32;
    let at = (args["x"].as_f64().unwrap(), args["y"].as_f64().unwrap());
    let front = args["front"].as_i64().unwrap() as i32;
    let route = args["route"].as_str().unwrap();
    let op = args["op"].as_str().unwrap();
    let name = args["gap"].as_str().unwrap();
    let count = if op == "double" { 2 } else { 1 };
    let keys = if route == "process" {
        Route::Process(pid)
    } else {
        Route::HidTap
    };
    for ms in args["settings"].as_array().unwrap() {
        let target = windows::candidates()
            .into_iter()
            .find(|w| w.pid == pid && w.window_id == id)
            .unwrap();
        assert_eq!(windows::front_process_pid(), Some(front));
        assert_eq!(front == pid, route == "hid");
        let b = &target.bounds;
        assert!(at.0 >= b.x && at.0 < b.right() && at.1 >= b.y && at.1 < b.bottom());
        if op == "hover" {
            move_pointer(b.x + 5., b.bottom() - 10., || false).unwrap();
            sleep(Duration::from_millis(60));
        }
        TRIAL.replace(ms.as_u64().map(|n| (name.into(), Duration::from_millis(n))));
        POSTS.with_borrow_mut(|p| p.clear());
        let cancelled = || windows::front_process_pid() != Some(front);
        let start = now();
        let result = match op {
            "click" | "double" if route == "window" => window_events::click(
                &WindowAddress {
                    pid,
                    window_id: id,
                    origin: (b.x, b.y),
                },
                if args["web"] == true {
                    Activation::Chromium
                } else {
                    Activation::Primed
                },
                at,
                count,
                &cancelled,
                &Cell::new(false),
            ),
            "click" | "double" | "hover" => click(at.0, at.1, MouseButton::Left, count, &cancelled),
            "scroll" => scroll(Some(at), 0, -12, &cancelled),
            "drag" | "abort_drag" => drag(at, (at.0 + 128., at.1), |_, _| Ok(()), &|| {
                cancelled() || (op == "abort_drag" && POSTS.with_borrow(|p| p.len() >= 2))
            }),
            "text" => type_text(keys, "01234567890123456789界", &cancelled, |_| {
                check_input(&cancelled).map(|()| None)
            }),
            "chord" | "abort_chord" => {
                // Isolate gap cost after translation. Live layout and AX checks
                // run separately through the actual long-lived service.
                let poster = Poster::new(keys).unwrap();
                let chord = keymap::parse_chord(&["Shift+Left".into()]).unwrap();
                let events: Vec<_> = plan::chord_plan(&chord)
                    .iter()
                    .map(|s| poster.stroke_event(s).unwrap())
                    .collect();
                check_keyboard().unwrap();
                post_chord(
                    &events,
                    |n| check_input(&|| cancelled() || (op == "abort_chord" && n == 1)),
                    |e| poster.post(e),
                )
            }
            _ => panic!("unknown operation"),
        };
        let end = now();
        if op.starts_with("abort") {
            assert_eq!(result.unwrap_err().code, "CuaActionOutcomeUnknown");
        } else {
            result.unwrap();
        }
        let posts = POSTS.take();
        // A covered renderer can publish click after mouse-up, even
        // hundreds of milliseconds later. Isolate independent attempts
        // after recording the return time. Never extend the measured hold.
        let settle = if args["web"] == true { 400 } else { 120 };
        sleep(Duration::from_millis(settle));
        let held = CGEventSource::button_state(
            CGEventSourceStateID::CombinedSessionState,
            CGMouseButton::Left,
        ) || check_keyboard().is_err();
        println!(
            "trial {}",
            json!({"dispatch":start,"end":end,"posts":posts,"ms":ms,"held":held})
        );
        assert!(!held);
    }
}
