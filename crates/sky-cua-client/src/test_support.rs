//! Helpers shared by the unit tests, which all run as threads of one process.

use std::time::{Duration, Instant};

/// Wait for the effect of closing a descriptor, such as a pipe hangup or a
/// released lock. A child that another test thread is spawning keeps a copy of
/// every open descriptor until it execs, which can delay that effect.
pub(crate) fn wait_for_close(mut took_effect: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !took_effect() {
        assert!(Instant::now() < deadline, "closing had no effect");
        std::thread::sleep(Duration::from_millis(5));
    }
}
