//! Phone-use runtime.
//!
//! The daemon dispatches into [`PhoneManager`], which owns session state, a
//! per-session capability-profile cache, and the [`CommandRunner`] that the
//! ADB, companion and scrcpy lanes share. Phone-use needs Unix process
//! control, so other platforms get a stand-in that reports it as unsupported.

#[cfg(unix)]
mod adb;
#[cfg(unix)]
mod command;
#[cfg(unix)]
mod cursor;
#[cfg(unix)]
mod device;
#[cfg(unix)]
mod direct;
#[cfg(unix)]
mod manager;
#[cfg(unix)]
mod mapping;
#[cfg(unix)]
mod protocol;
#[cfg(unix)]
mod scrcpy;
#[cfg(unix)]
mod snapshot;
mod unsupported;

#[cfg(all(test, unix))]
mod tests;

#[cfg(unix)]
pub use command::{CommandError, CommandOutput, CommandRunner};
#[cfg(unix)]
pub use direct::{DirectRuntime, DirectRuntimeHandle};
#[cfg(unix)]
pub use manager::{PhoneManager, ScrcpyAdoptionCandidate};
#[cfg(unix)]
pub use scrcpy::host_scrcpy_default_max_size;
/// Platform-independent stand-in used on non-Unix hosts (and by tests that
/// exercise the unsupported-platform fallback on Unix hosts).
pub use unsupported::PhoneManager as UnsupportedPhoneManager;
#[cfg(not(unix))]
pub use unsupported::{PhoneManager, ScrcpyAdoptionCandidate, host_scrcpy_default_max_size};
