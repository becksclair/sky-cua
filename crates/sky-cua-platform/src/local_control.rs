//! Notices the person at the Mac while an agent works in a shared window.

use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interruption {
    /// Any local input except Escape.
    Activity,
    Escape,
    /// Nothing can notice the person any more.
    Lost,
}

/// Called on the monitor's own thread before any later input is examined, so
/// it must return at once.
pub type OnInterrupt = Arc<dyn Fn(Interruption) + Send + Sync>;

/// Monitors until it is dropped.
pub trait LocalControl: Send + Sync {
    /// Read this before starting an observation.
    fn mark(&self) -> u64;

    /// Call with the finished observation. After a pause this arms the monitor
    /// again, so the person must have asked to resume before `mark` was read.
    /// Returns false if anything interrupted since `mark`, or if input is held
    /// down now.
    fn ready(&self, mark: u64) -> bool;

    /// True when no keys, modifiers, or mouse buttons are currently held down.
    fn input_idle(&self) -> bool {
        true
    }
}
