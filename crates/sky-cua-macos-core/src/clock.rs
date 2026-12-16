//! The clock ScreenCaptureKit stamps frames with.

use std::sync::OnceLock;
use std::time::Duration;

/// Mach ticks, such as a frame's display time, since boot.
#[allow(deprecated)]
pub fn mach_time(ticks: u64) -> Duration {
    static TIMEBASE: OnceLock<libc::mach_timebase_info> = OnceLock::new();
    let ratio = TIMEBASE.get_or_init(|| {
        let mut info = libc::mach_timebase_info { numer: 0, denom: 1 };
        // SAFETY: valid output storage; ratio is fixed for this boot.
        unsafe { libc::mach_timebase_info(&mut info) };
        info
    });
    let ns = u128::from(ticks) * u128::from(ratio.numer) / u128::from(ratio.denom);
    Duration::from_nanos(ns.try_into().unwrap_or(u64::MAX))
}

#[allow(deprecated)]
pub fn now() -> Duration {
    // SAFETY: no preconditions. Same clock as SCStreamFrameInfoDisplayTime.
    mach_time(unsafe { libc::mach_absolute_time() })
}
