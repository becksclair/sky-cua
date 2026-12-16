//! Raises that follow background input.
//!
//! An application can order its own window forward when it is clicked or
//! opens a menu, often after the input call returned. The order is compared
//! once before the response and then sampled for a short while. A raise seen
//! later is reported by the next action or window observation, so no action
//! waits for one. Nothing here reorders windows.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sky_cua_platform::model::DiagnosticEntry;

use crate::windows;

/// How long after the input a raise is still attributed to it.
const WATCH: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Default)]
pub(super) struct WindowOrder(Arc<Mutex<State>>);

/// One reading of the window list, front to back.
#[derive(Debug, Clone)]
pub(super) struct Order {
    started: Instant,
    finished: Instant,
    windows: Vec<u32>,
}

impl Order {
    /// Reads the list. Call it without holding the state lock.
    fn read() -> Self {
        let started = Instant::now();
        let windows = windows::application_window_order();
        Self {
            started,
            finished: Instant::now(),
            windows,
        }
    }
}

#[derive(Debug, Default)]
struct State {
    /// At most one per window.
    watches: Vec<Watch>,
    /// Raises no response has reported yet.
    raised: Vec<DiagnosticEntry>,
    /// Windows seen raised since the latest baseline, so the input under way
    /// does not report the same raise again. Input is serialized.
    seen: Vec<u32>,
    /// One task samples for every watch.
    sampling: bool,
}

#[derive(Debug)]
struct Watch {
    target: u32,
    before: Order,
    until: Instant,
    activating: bool,
}

/// Desktop input is serialized. Keep sampling unrelated windows while an
/// explicit focus request is in flight, without holding the lock across AX.
pub(super) struct Activation<'a>(&'a WindowOrder);

impl Activation<'_> {
    pub fn confirm(self) {
        self.0.state().watches.retain(|watch| !watch.activating);
    }
}

impl Drop for Activation<'_> {
    fn drop(&mut self) {
        // Declined or interrupted attempts leave the original deadline intact.
        for watch in &mut self.0.state().watches {
            watch.activating = false;
        }
    }
}

impl State {
    /// Starts new input from `order`.
    fn begin(&mut self, order: &Order) {
        self.check(order);
        self.seen.clear();
    }

    fn check(&mut self, now: &Order) {
        self.watches.retain(|watch| {
            if now.started >= watch.until {
                return false;
            }
            // A reading that overlaps the baseline can be the older one.
            if watch.activating || now.started < watch.before.finished {
                return true;
            }
            let Some(raise) = raise(watch.target, &watch.before.windows, &now.windows) else {
                return true;
            };
            self.raised.push(raise);
            self.seen.push(watch.target);
            false
        });
    }

    /// Watches `target` from `before`, or from `now` if a raise was already
    /// recorded in between. Replaces the watch of earlier input, which `now`
    /// has settled. Returns whether a later raise is still possible.
    fn follow(&mut self, target: u32, before: Order, now: &Order) -> bool {
        let before = if self.seen.contains(&target) {
            now.clone()
        } else {
            before
        };
        self.watches.retain(|watch| watch.target != target);
        if before.windows.first() == Some(&target) || !before.windows.contains(&target) {
            return false;
        }
        self.watches.push(Watch {
            target,
            before,
            until: now.finished + WATCH,
            activating: false,
        });
        self.check(now);
        self.watches.iter().any(|watch| watch.target == target)
    }
}

impl WindowOrder {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The order before input. Watches of earlier input go on, because this
    /// input may still be refused.
    pub fn before(&self) -> Order {
        let order = Order::read();
        self.state().begin(&order);
        order
    }

    /// Compares the order once, then keeps watching without the caller.
    /// Returns whether a later raise is still possible.
    pub fn follow(&self, target: u32, before: Order) -> bool {
        let now = Order::read();
        let mut state = self.state();
        state.check(&now);
        let watching = state.follow(target, before, &now);
        if watching && !std::mem::replace(&mut state.sampling, true) {
            tokio::spawn(self.clone().sample());
        }
        watching
    }

    async fn sample(self) {
        loop {
            tokio::time::sleep(POLL).await;
            let now = Order::read();
            let mut state = self.state();
            state.check(&now);
            if state.watches.is_empty() {
                state.sampling = false;
                return;
            }
        }
    }

    /// Record raises that already happened, then ignore the requested raise.
    pub fn activating(&self, windows: &[u32]) -> Activation<'_> {
        self.pause(windows, &Order::read())
    }

    fn pause(&self, windows: &[u32], now: &Order) -> Activation<'_> {
        let mut state = self.state();
        state.check(now);
        for watch in &mut state.watches {
            watch.activating = windows.contains(&watch.target);
        }
        Activation(self)
    }

    /// Raises not reported yet, each returned once.
    pub fn take(&self) -> Vec<DiagnosticEntry> {
        std::mem::take(&mut self.state().raised)
    }

    /// Returns raises whose report was discarded, ahead of any newer ones.
    pub fn restore(&self, raised: Vec<DiagnosticEntry>) {
        self.state().raised.splice(0..0, raised);
    }
}

/// The recipient can order its window forward even when its app stays
/// inactive. Only report a change relative to a window seen in both samples.
fn raise(target: u32, before: &[u32], after: &[u32]) -> Option<DiagnosticEntry> {
    let old = before.iter().position(|&id| id == target)?;
    let new = after.iter().position(|&id| id == target)?;
    before[..old]
        .iter()
        .any(|id| after[new + 1..].contains(id))
        .then(|| DiagnosticEntry {
            code: "WindowOrderChanged".to_string(),
            message: format!(
                "macOS window {target} was above a previously higher window after background input"
            ),
            details: None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reading that takes 1 ms, `ms` after `start`.
    fn at(start: Instant, ms: u64, windows: &[u32]) -> Order {
        let started = start + Duration::from_millis(ms);
        Order {
            started,
            finished: started + Duration::from_millis(1),
            windows: windows.to_vec(),
        }
    }

    #[test]
    fn background_input_can_raise_its_window_past_the_cover_and_a_sibling() {
        let before = [10, 31, 30];
        let raised = raise(30, &before, &[30, 10, 31]).unwrap();
        assert_eq!(raised.code, "WindowOrderChanged");
        assert!(raise(30, &before, &[10, 30, 31]).is_some());
        assert!(raise(30, &before, &before).is_none());
        assert!(raise(30, &before, &[31, 30]).is_none());
        assert!(raise(30, &before, &[31, 10]).is_none());
        assert!(raise(30, &[10], &[30, 10]).is_none());
    }

    #[test]
    fn a_late_raise_is_reported_once_and_only_within_the_watch() {
        let t = Instant::now();
        let mut state = State::default();
        assert!(state.follow(30, at(t, 0, &[10, 30]), &at(t, 10, &[10, 30])));
        state.check(&at(t, 300, &[30, 10]));
        state.check(&at(t, 350, &[10, 30]));
        state.check(&at(t, 400, &[30, 10]));
        assert_eq!(state.raised.len(), 1);

        assert!(state.follow(30, at(t, 500, &[10, 30]), &at(t, 510, &[10, 30])));
        state.check(&at(t, 5_000, &[30, 10]));
        assert_eq!(state.raised.len(), 1);
        assert!(state.watches.is_empty());
    }

    #[test]
    fn quick_input_neither_drops_nor_repeats_an_earlier_raise() {
        let t = Instant::now();
        let mut state = State::default();
        let press = |state: &mut State| {
            assert!(state.follow(30, at(t, 0, &[10, 30]), &at(t, 10, &[10, 30])));
        };
        // Input that is refused takes a reading and nothing else.
        press(&mut state);
        state.check(&at(t, 100, &[10, 30]));
        state.check(&at(t, 300, &[30, 10]));
        assert_eq!(std::mem::take(&mut state.raised).len(), 1);

        // The earlier raise is recorded while a second press is under way.
        press(&mut state);
        let second = at(t, 400, &[10, 30]);
        state.begin(&second);
        state.check(&at(t, 420, &[30, 10]));
        assert!(!state.follow(30, second, &at(t, 440, &[30, 10])));
        assert_eq!(std::mem::take(&mut state.raised).len(), 1);

        // Later input to the same window reports its own raise.
        let third = at(t, 500, &[10, 30]);
        state.begin(&third);
        assert!(state.seen.is_empty());
        state.follow(30, third, &at(t, 510, &[30, 10]));
        assert_eq!(state.raised.len(), 1);
    }

    #[test]
    fn only_a_confirmed_activation_ends_the_original_watch() {
        let t = Instant::now();
        for (confirmed, delay, expected) in [(false, 500, 1), (true, 500, 0), (false, 2100, 0)] {
            let order = WindowOrder::default();
            let before = at(t, 0, &[10, 30, 40]);
            for id in [30, 40] {
                assert!(
                    order
                        .state()
                        .follow(id, before.clone(), &at(t, 10, &before.windows))
                );
            }
            {
                let attempt = order.pause(&[30], &at(t, 100, &before.windows));
                order.state().check(&at(t, 200, &[40, 30, 10]));
                let independent = order.take();
                assert_eq!(independent.len(), 1);
                assert!(independent[0].message.contains("window 40"));
                if confirmed {
                    attempt.confirm();
                }
            }
            order.state().check(&at(t, delay, &[30, 10, 40]));
            assert_eq!(order.take().len(), expected);
        }
    }

    #[test]
    fn a_reading_older_than_the_baseline_is_not_compared() {
        let t = Instant::now();
        let mut state = State::default();
        state.follow(30, at(t, 50, &[10, 30]), &at(t, 60, &[10, 30]));
        state.check(&at(t, 50, &[30, 10]));
        assert!(state.raised.is_empty());
    }
}
