//! Read-only session guard shared by interactive control and preview.
use objc2_core_foundation::{CFBoolean, CFDictionary, CFRetained, CFString, CFType};
use objc2_core_graphics::CGSessionCopyCurrentDictionary;

pub(crate) fn ready() -> bool {
    check(false)
}

/// Like `ready`, but a moment without any front application does not count
/// as a lost session.
pub(crate) fn active() -> bool {
    check(true)
}

fn check(without_front: bool) -> bool {
    let Some(dict) = CGSessionCopyCurrentDictionary() else {
        return false;
    };
    // SAFETY: CGSession returns immutable string keys and CF property list values.
    let dict: CFRetained<CFDictionary<CFString, CFType>> =
        unsafe { CFRetained::cast_unchecked(dict) };
    let flag = |name: &str| {
        dict.get(&CFString::from_str(name))
            .and_then(|v| v.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
    };

    // NSWorkspace's frontmost application goes stale without a main run
    // loop. A synchronous name lookup also handles unbundled apps.
    let Some(pid) = crate::windows::front_process_pid() else {
        return without_front && console_ready(flag, &[]);
    };
    let mut name = [0u8; 128];
    // SAFETY: the buffer is writable for the supplied byte count.
    let len = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
    len > 0 && console_ready(flag, &name)
}

fn console_ready(flag: impl Fn(&str) -> Option<bool>, front: &[u8]) -> bool {
    // CGSession.h spells LoginDone with one S, unlike OnConsole. The
    // optional lock key may be absent, so check the login window as well.
    flag("kCGSSessionOnConsoleKey") == Some(true)
        && flag("kCGSessionLoginDoneKey") == Some(true)
        && flag("CGSSessionScreenIsLocked") != Some(true)
        && !front.starts_with(b"loginwindow\0")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_logged_in_unlocked_console_is_ready() {
        let ready = |console, login, locked, front: &[u8]| {
            console_ready(
                |name| match name {
                    "kCGSSessionOnConsoleKey" => console,
                    "kCGSessionLoginDoneKey" => login,
                    "CGSSessionScreenIsLocked" => locked,
                    _ => None,
                },
                front,
            )
        };
        let app = b"Fixture\0";
        assert!(ready(Some(true), Some(true), None, app));
        assert!(ready(Some(true), Some(true), Some(false), app));
        assert!(!ready(Some(true), Some(true), None, b"loginwindow\0"));
        assert!(!ready(Some(true), Some(true), Some(true), app));
        assert!(!ready(Some(false), Some(true), None, app));
        assert!(!ready(Some(true), None, None, app));
    }
}
