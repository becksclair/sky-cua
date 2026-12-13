//! IOKit power assertion calls.

use objc2_core_foundation::CFString;

use super::{AssertionKind, PowerAssertionProvider};

/// `kIOPMAssertionLevelOn`.
const ASSERTION_LEVEL_ON: u32 = 255;
/// `kIOReturnSuccess`.
const IO_RETURN_SUCCESS: i32 = 0;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: *const CFString,
        level: u32,
        name: *const CFString,
        assertion_id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(assertion_id: u32) -> i32;
}

pub(super) struct IoKitPowerAssertions;

impl PowerAssertionProvider for IoKitPowerAssertions {
    fn create(&self, kind: AssertionKind, name: &str) -> Result<u32, String> {
        let assertion_type = CFString::from_str(kind.type_name());
        let name = CFString::from_str(name);
        let mut id = 0;
        // SAFETY: both CFStrings outlive the call and `id` is a valid out
        // pointer; IOKit copies what it keeps.
        let result = unsafe {
            IOPMAssertionCreateWithName(&*assertion_type, ASSERTION_LEVEL_ON, &*name, &mut id)
        };
        if result == IO_RETURN_SUCCESS {
            Ok(id)
        } else {
            Err(format!("IOPMAssertionCreateWithName returned {result:#x}"))
        }
    }

    fn release(&self, id: u32) -> Result<(), String> {
        // SAFETY: plain integer call; an unknown id returns an error code.
        let result = unsafe { IOPMAssertionRelease(id) };
        if result == IO_RETURN_SUCCESS {
            Ok(())
        } else {
            Err(format!("IOPMAssertionRelease returned {result:#x}"))
        }
    }
}
