//! Which windows may still change because of an input that was sent.
//!
//! An input is recorded just before its first possible write, so a refusal
//! that sent nothing leaves no trace and cannot hide an earlier input. Only a
//! readback by the code that made the write confirms an effect. A success
//! message or an acknowledgement does not.
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use sky_cua_platform::model::FocusedApp;
use sky_cua_platform::process::darwin::{ProcessGeneration, process_generation};

use crate::clock;
use crate::request::parse_window_handle;

/// Windows remembered for each process. Older ones are combined, not dropped.
const WINDOWS: usize = 16;

/// A process, and the window in it if the request named one.
type Target = (u32, Option<u32>);

#[derive(Debug, Clone, Default)]
pub struct Effects(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    processes: HashMap<u32, Process>,
    /// Something was sent without a known recipient.
    stray: bool,
}

#[derive(Debug)]
struct Process {
    owner: ProcessGeneration,
    /// Least recently written first.
    windows: Vec<(Option<u32>, Effect)>,
    /// The windows that no longer fit. Nothing settles this again.
    older: Option<Effect>,
}

#[derive(Debug, Clone, Copy)]
struct Effect {
    /// The action that made the latest write.
    action: u64,
    /// That action returned success after its last write.
    finished: bool,
    /// When that action read its effect back.
    seen: Option<Duration>,
    /// An earlier action never returned success. Its write may still arrive,
    /// so nothing sent later can settle it.
    lost: bool,
}

impl Effect {
    fn pending(&self, frame: Option<Duration>) -> bool {
        let hidden = |frame| self.seen.is_none_or(|seen| frame <= seen);
        self.lost || !self.finished || frame.is_some_and(hidden)
    }

    /// As uncertain as either, and proven only as late as both.
    fn combine(self, other: Self) -> Self {
        Self {
            action: 0,
            finished: self.finished && other.finished,
            seen: self.seen.zip(other.seen).map(|(a, b)| a.max(b)),
            lost: self.lost || other.lost,
        }
    }
}

impl Process {
    fn sent(&mut self, window: Option<u32>, action: u64) {
        let index = self.windows.iter().position(|(id, _)| *id == window);
        let before = index.map(|index| self.windows.remove(index).1);
        let lost = before
            .is_some_and(|effect| effect.lost || (effect.action != action && !effect.finished));
        if self.windows.len() == WINDOWS {
            let oldest = Effect {
                action: 0,
                ..self.windows.remove(0).1
            };
            self.older = Some(self.older.map_or(oldest, |older| older.combine(oldest)));
        }
        let effect = Effect {
            action,
            finished: false,
            seen: None,
            lost,
        };
        self.windows.push((window, effect));
    }
}

/// What one action may write to. Clones share it, including those held by a
/// worker that outlives the request.
#[derive(Debug, Clone, Default)]
pub struct Writer(Option<Arc<Action>>);

#[derive(Debug)]
struct Action {
    id: u64,
    targets: Vec<Option<Target>>,
    effects: Effects,
}

impl Effects {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn writer<'a>(&self, apps: impl IntoIterator<Item = Option<&'a FocusedApp>>) -> Writer {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let target = |app: Option<&FocusedApp>| {
            let app = app?;
            let window = app.window_handle.as_deref().and_then(parse_window_handle);
            Some((app.pid?, window))
        };
        Writer(Some(Arc::new(Action {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            targets: apps.into_iter().map(target).collect(),
            effects: self.clone(),
        })))
    }

    /// Marks `pid` as having an unsettled write whose outcome is unknown.
    pub fn taint_process(&self, pid: u32) {
        let Some(owner) = process_generation(pid) else {
            return;
        };
        let mut state = self.state();
        state
            .processes
            .retain(|pid, process| process_generation(*pid) == Some(process.owner));
        let process = state.processes.entry(pid).or_insert_with(|| Process {
            owner,
            windows: Vec::new(),
            older: None,
        });
        process.sent(None, 0);
        if let Some((_, effect)) = process.windows.last_mut() {
            effect.lost = true;
        }
    }

    /// Whether a read of `owner` may predate an effect. `frame` is when the
    /// preview frame that equals the screenshot was shown, or zero if none
    /// does. Pass `None` without a preview. Nothing can then show an effect,
    /// which the read reports separately, so only an input that never returned
    /// success counts.
    pub fn pending(&self, owner: ProcessGeneration, frame: Option<Duration>) -> bool {
        let state = self.state();
        (frame.is_some() && state.stray)
            || state
                .processes
                .get(&owner.pid)
                .filter(|process| process.owner == owner)
                .is_some_and(|process| {
                    let windows = process.windows.iter().map(|(_, effect)| effect);
                    windows
                        .chain(&process.older)
                        .any(|effect| effect.pending(frame))
                })
    }
}

impl Writer {
    /// Call just before a possible write.
    pub fn sending(&self) {
        let Some(action) = &self.0 else { return };
        let mut state = action.effects.state();
        state
            .processes
            .retain(|pid, process| process_generation(*pid) == Some(process.owner));
        for target in &action.targets {
            let Some((pid, window)) = *target else {
                state.stray = true;
                continue;
            };
            // A process that has gone receives nothing.
            let Some(owner) = process_generation(pid) else {
                continue;
            };
            let process = state.processes.entry(pid).or_insert_with(|| Process {
                owner,
                windows: Vec::new(),
                older: None,
            });
            process.sent(window, action.id);
        }
    }

    fn update(&self, change: impl Fn(&mut Effect)) {
        let Some(action) = &self.0 else { return };
        let mut state = action.effects.state();
        for (pid, window) in action.targets.iter().flatten() {
            let Some(process) = state.processes.get_mut(pid) else {
                continue;
            };
            for (id, effect) in &mut process.windows {
                if id == window && effect.action == action.id {
                    change(effect);
                }
            }
        }
    }

    /// Call after reading back what the last write changed. It counts only
    /// once the action also returns success.
    pub fn confirm(&self) {
        let now = clock::now();
        self.update(|effect| effect.seen = Some(now));
    }

    pub fn finish(&self) {
        self.update(|effect| effect.finished = true);
    }

    /// Records the first event that `work` posts from this thread, if any.
    pub fn posting<T>(&self, work: impl FnOnce() -> T) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                POSTING.take();
            }
        }
        POSTING.set(Some(self.clone()));
        let _clear = Clear;
        work()
    }
}

thread_local! {
    static POSTING: RefCell<Option<Writer>> = const { RefCell::new(None) };
}

/// Every synthetic event passes here just before it is posted. An
/// Accessibility lane records its own writes, so it sets no writer.
pub fn posting_event() {
    if let Some(writer) = POSTING.take() {
        writer.sending();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A preview is live, but no frame equals the screenshot.
    const UNMATCHED: Option<Duration> = Some(Duration::ZERO);

    fn app(window: &str) -> FocusedApp {
        serde_json::from_value(serde_json::json!({
            "app_id": "test", "name": "test",
            "pid": std::process::id(), "window_handle": window,
        }))
        .unwrap()
    }

    fn owner() -> ProcessGeneration {
        process_generation(std::process::id()).unwrap()
    }

    fn later() -> Option<Duration> {
        Some(clock::now() + Duration::from_secs(60))
    }

    /// One action that writes to `window` and then runs `rest`.
    fn act(effects: &Effects, window: &str, rest: impl FnOnce(&Writer)) -> Writer {
        let writer = effects.writer([Some(&app(window))]);
        writer.sending();
        rest(&writer);
        writer
    }

    fn proven(writer: &Writer) {
        writer.confirm();
        writer.finish();
    }

    #[test]
    fn only_a_readback_and_a_later_frame_settle_an_effect() {
        let effects = Effects::default();
        assert!(!effects.pending(owner(), UNMATCHED));

        // Success alone, at any frame time.
        act(&effects, "1", Writer::finish);
        for frame in [UNMATCHED, later()] {
            assert!(effects.pending(owner(), frame), "{frame:?}");
        }
        // Nothing can show the effect without a preview.
        assert!(!effects.pending(owner(), None));

        act(&effects, "1", proven);
        assert!(effects.pending(owner(), UNMATCHED));
        assert!(!effects.pending(owner(), later()));

        let reused = ProcessGeneration {
            started_at_micros: owner().started_at_micros + 1,
            ..owner()
        };
        act(&effects, "1", |_| {});
        assert!(!effects.pending(reused, UNMATCHED));
    }

    #[test]
    fn a_readback_without_an_answer_proves_nothing() {
        let effects = Effects::default();
        act(&effects, "1", Writer::confirm);
        for frame in [None, later()] {
            assert!(effects.pending(owner(), frame));
        }
    }

    #[test]
    fn nothing_sent_later_settles_an_input_that_never_returned() {
        for window in ["1", "2"] {
            let effects = Effects::default();
            act(&effects, "1", |_| {});
            act(&effects, window, proven);
            act(&effects, window, proven);
            for frame in [None, later()] {
                assert!(effects.pending(owner(), frame), "{window}");
            }
        }
    }

    #[test]
    fn each_window_needs_its_own_proof() {
        let effects = Effects::default();
        act(&effects, "1", Writer::finish);
        act(&effects, "2", proven);
        assert!(effects.pending(owner(), later()));
        act(&effects, "1", proven);
        assert!(!effects.pending(owner(), later()));
    }

    #[test]
    fn an_action_that_sent_nothing_changes_nothing() {
        let effects = Effects::default();
        let unsent = || effects.writer([Some(&app("1"))]);
        proven(&unsent());
        assert!(!effects.pending(owner(), UNMATCHED));

        // It neither settles an earlier effect nor reopens a settled one.
        act(&effects, "1", Writer::finish);
        proven(&unsent());
        assert!(effects.pending(owner(), later()));
        act(&effects, "1", proven);
        let refused = unsent();
        drop(refused);
        assert!(!effects.pending(owner(), later()));
    }

    #[test]
    fn a_late_write_by_an_old_worker_stays_pending() {
        let effects = Effects::default();
        let old = act(&effects, "1", proven);
        assert!(!effects.pending(owner(), later()));
        old.sending();
        assert!(effects.pending(owner(), None));
        let new = act(&effects, "1", proven);
        assert!(effects.pending(owner(), None));

        // The old action cannot answer for the new one.
        new.sending();
        proven(&old);
        assert!(effects.pending(owner(), None));
    }

    #[test]
    fn a_write_after_the_readback_needs_another() {
        let effects = Effects::default();
        act(&effects, "1", |writer| {
            writer.confirm();
            writer.sending();
            writer.finish();
        });
        assert!(effects.pending(owner(), later()));
    }

    #[test]
    fn a_preview_opened_later_still_needs_proof_of_an_earlier_input() {
        let effects = Effects::default();
        act(&effects, "1", Writer::finish);
        assert!(!effects.pending(owner(), None));
        assert!(effects.pending(owner(), later()));
    }

    #[test]
    fn a_reused_process_id_starts_without_the_old_effects() {
        let effects = Effects::default();
        let old = act(&effects, "1", |_| {});
        let previous = ProcessGeneration {
            started_at_micros: owner().started_at_micros - 1,
            ..owner()
        };
        let pid = owner().pid;
        effects.state().processes.get_mut(&pid).unwrap().owner = previous;
        assert!(!effects.pending(owner(), UNMATCHED));

        act(&effects, "1", proven);
        proven(&old);
        assert!(!effects.pending(owner(), later()));
        assert!(!effects.pending(previous, UNMATCHED));
    }

    #[test]
    fn windows_beyond_the_limit_are_combined_without_losing_doubt() {
        type Rest = fn(&Writer);
        let cases: [(Rest, bool, bool); 3] = [
            // An input that never returned, then success alone, then proof.
            (|_| {}, true, true),
            (Writer::finish, false, true),
            (proven, false, false),
        ];
        for (rest, without_preview, with_preview) in cases {
            let effects = Effects::default();
            let oldest = act(&effects, "1", rest);
            for window in 2..200 {
                act(&effects, &window.to_string(), proven);
            }
            {
                let state = effects.state();
                let process = &state.processes[&owner().pid];
                assert_eq!(process.windows.len(), WINDOWS);
                assert!(process.older.is_some());
            }
            // Neither its own late answer nor new proof settles it.
            proven(&oldest);
            act(&effects, "1", proven);
            assert_eq!(effects.pending(owner(), None), without_preview);
            assert_eq!(effects.pending(owner(), later()), with_preview);
            assert!(effects.pending(owner(), UNMATCHED));
        }
    }

    #[test]
    fn a_drag_marks_both_windows_and_an_unknown_recipient_marks_all() {
        let effects = Effects::default();
        let writer = effects.writer([Some(&app("1")), Some(&app("2"))]);
        writer.sending();
        writer.finish();
        act(&effects, "1", proven);
        assert!(effects.pending(owner(), later()));
        act(&effects, "2", proven);
        assert!(!effects.pending(owner(), later()));

        effects.writer([None]).sending();
        assert!(effects.pending(owner(), later()));
        assert!(!effects.pending(owner(), None));
    }

    #[test]
    fn posting_records_only_when_an_event_is_posted() {
        let effects = Effects::default();
        let writer = effects.writer([Some(&app("1"))]);
        writer.posting(|| {});
        posting_event();
        assert!(!effects.pending(owner(), UNMATCHED));
        writer.posting(posting_event);
        assert!(effects.pending(owner(), None));
    }

    #[test]
    fn taint_process_marks_owner_permanently_pending() {
        let effects = Effects::default();
        act(&effects, "1", proven);
        assert!(!effects.pending(owner(), later()));
        assert!(!effects.pending(owner(), None));

        effects.taint_process(std::process::id());
        assert!(effects.pending(owner(), None));
        assert!(effects.pending(owner(), later()));
        // Later proven writes to a window do not clear a lost process taint.
        act(&effects, "1", proven);
        assert!(effects.pending(owner(), None));
        assert!(effects.pending(owner(), later()));
    }
}
