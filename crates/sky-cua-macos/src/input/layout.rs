//! Text Input Services can assert when rebuilding its source list off the
//! main queue. Only the main-thread service future reads Carbon metadata.
//! The blocking writer waits for a decision, never delegates a write.
use std::ptr::NonNull;
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

use objc2::MainThreadMarker;
use objc2_core_foundation::{
    CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFRunLoop, CFString, CFType,
    kCFRunLoopDefaultMode,
};
use tokio::sync::mpsc as channel;

use super::*;
use keymap::{KeyChord, KeyTarget, Modifiers, vk};

type HotKeys = CFArray<CFDictionary<CFString, CFType>>;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> *mut CFType;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut CFType;
    static kTISPropertyUnicodeKeyLayoutData: *const CFString;
    fn TISGetInputSourceProperty(source: &CFType, key: *const CFString) -> *const CFType;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        layout: *const u8,
        key: u16,
        action: u16,
        modifiers: u32,
        keyboard: u32,
        options: u32,
        dead: &mut u32,
        capacity: usize,
        length: &mut usize,
        output: *mut u16,
    ) -> i32;
    fn CopySymbolicHotKeys(out: &mut *mut HotKeys) -> i32;
}

type Lookup = Result<u16, BackendError>;

struct Query {
    chord: KeyChord,
    reply: mpsc::Sender<Lookup>,
}

static REQUESTS: OnceLock<channel::Sender<Query>> = OnceLock::new();

/// Poll the daemon on the process main thread. Resolve only metadata here.
/// A dropped or timed-out worker never leaves an input task on this queue.
pub async fn with_keyboard_layout<F: Future>(service: F) -> F::Output {
    let main = MainThreadMarker::new().expect("keyboard layout service requires the main thread");
    let (tx, rx) = channel::channel(1);
    assert!(REQUESTS.set(tx).is_ok());
    serve(service, rx, |chord| resolve(main, chord)).await
}

async fn serve<F: Future>(
    service: F,
    mut rx: channel::Receiver<Query>,
    read: impl Fn(&KeyChord) -> Lookup,
) -> F::Output {
    tokio::pin!(service);
    loop {
        tokio::select! {
            biased;
            result = &mut service => return result,
            Some(query) = rx.recv() => {
                let _ = query.reply.send(read(&query.chord));
            }
        }
    }
}

fn unavailable() -> BackendError {
    BackendError::new(
        BackendErrorCode::ActionUnsupportedForEnvironment,
        "Cannot verify a direct key on this keyboard layout. Use type_text for literal text.",
    )
}

pub(crate) fn prepare(chord: &KeyChord) -> Result<KeyChord, BackendError> {
    match chord.key {
        None => return Ok(chord.clone()),
        Some(KeyTarget::VirtualKey(_)) if chord.modifiers.is_empty() => return Ok(chord.clone()),
        // A Unicode payload uses virtual key zero. With Command that can
        // accidentally select everything. Never synthesize such a chord.
        Some(KeyTarget::Character(_)) if !chord.modifiers.is_empty() => return Err(unavailable()),
        Some(KeyTarget::Character(_)) => return Ok(chord.clone()),
        _ => {}
    }
    let code = lookup(chord, MainThreadMarker::new(), resolve, REQUESTS.get())?;
    Ok(KeyChord {
        key: Some(KeyTarget::VirtualKey(code)),
        modifiers: chord.modifiers,
    })
}

// Never enqueue work on the caller's own thread. The marker is required
// by resolve, so worker threads cannot call Carbon directly.
fn lookup<M>(
    chord: &KeyChord,
    main: Option<M>,
    read: impl FnOnce(M, &KeyChord) -> Lookup,
    tx: Option<&channel::Sender<Query>>,
) -> Lookup {
    if let Some(main) = main {
        return read(main, chord);
    }
    request(
        tx.ok_or_else(unavailable)?,
        chord,
        Duration::from_millis(250),
    )
}

fn request(tx: &channel::Sender<Query>, chord: &KeyChord, timeout: Duration) -> Lookup {
    let (reply, result) = mpsc::channel();
    tx.try_send(Query {
        chord: chord.clone(),
        reply,
    })
    .map_err(|_| unavailable())?;
    result.recv_timeout(timeout).map_err(|_| {
        BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "Keyboard metadata service did not respond in time.",
        )
    })?
}

fn resolve(_main: MainThreadMarker, chord: &KeyChord) -> Lookup {
    // Drain pending source-change notifications even when the CLI service
    // has no AppKit event loop. Never retain translations between presses.
    // SAFETY: immutable CoreFoundation run loop mode, on the main thread.
    CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0., false);
    let code = direct_key(chord).ok_or_else(unavailable)?;
    match reserved(code, chord.modifiers) {
        Some(false) => Ok(code),
        Some(true) => Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "The system reserves this key combination.",
        )),
        None => Err(BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "Cannot verify system keyboard shortcuts.",
        )),
    }
}

fn direct_key(chord: &KeyChord) -> Option<u16> {
    let mods = chord.modifiers;
    let code = match chord.key.clone()? {
        KeyTarget::VirtualKey(code) => {
            // Letter shortcuts (including select-all in set_value) must
            // still mean the requested letter. Never relocate a chord.
            if (mods.command || mods.control)
                && let Some(ch) =
                    ('a'..='z').find(|ch| keymap::ansi_character_key(*ch) == Some(code))
                && translate(&*layout()?, code, mods.command)? != ch
            {
                return None;
            }
            code
        }
        KeyTarget::Character(_) => return None,
        KeyTarget::Layout(ch) => {
            let layout = layout()?;
            unique_key(ch, |code| translate(&layout, code, false))?
        }
    };
    Some(code)
}

fn unique_key(ch: char, mut read: impl FnMut(u16) -> Option<char>) -> Option<u16> {
    // Only the main printable block. Exclude modifiers, arrows and keypad.
    let mut keys = (0..=vk::ANSI_GRAVE)
        .filter(|&code| !matches!(code, vk::RETURN | vk::TAB) && read(code) == Some(ch));
    let key = keys.next()?;
    keys.next().is_none().then_some(key)
}

fn layout() -> Option<CFRetained<CFData>> {
    // SAFETY: TIS Copy functions return +1 objects. The property is
    // borrowed until the owning source is released. Retain the data here.
    unsafe {
        let source = CFRetained::from_raw(NonNull::new(TISCopyCurrentKeyboardInputSource())?);
        let layout = CFRetained::from_raw(NonNull::new(TISCopyCurrentKeyboardLayoutInputSource())?);
        // An IME may supply a fallback layout that does not describe the active source.
        if source != layout {
            return None;
        }
        let value =
            TISGetInputSourceProperty(&layout, kTISPropertyUnicodeKeyLayoutData).as_ref()?;
        let data = value.downcast_ref::<CFData>()?;
        (!data.is_empty()).then(|| CFRetained::retain(NonNull::from(data)))
    }
}

fn translate(layout: &CFData, code: u16, command: bool) -> Option<char> {
    let mut units = [0; 2];
    let mut dead = 0;
    let mut length = 0;
    // SAFETY: immutable TIS 'uchr' data lives through this call. The output
    // capacity matches the buffer. KeyDown, Carbon cmdKey >> 8, no options.
    let status = unsafe {
        UCKeyTranslate(
            layout.as_bytes_unchecked().as_ptr(),
            code,
            0,
            u32::from(command),
            LMGetKbdType().into(),
            0,
            &mut dead,
            units.len(),
            &mut length,
            units.as_mut_ptr(),
        )
    };
    if status != 0 || dead != 0 {
        return None;
    }
    let mut chars = char::decode_utf16(units.get(..length)?.iter().copied());
    let ch = chars.next()?.ok()?;
    chars.next().is_none().then_some(ch)
}

fn matches_modifiers(code: u16, flags: i64, mods: Modifiers) -> bool {
    let mask = (i64::from(mods.command) << 8)
        | (i64::from(mods.shift) << 9)
        | (i64::from(mods.option) << 11)
        | (i64::from(mods.control) << 12)
        | (i64::from(mods.function) << 17);
    // Navigation and function keys carry Fn even when the caller did
    // not specify it. Respect reservations with either spelling.
    let relevant = if keymap::is_secondary_fn_key(code) {
        0x1b00
    } else {
        0x21b00
    };
    (flags ^ mask) & relevant == 0
}

fn reserved(code: u16, mods: Modifiers) -> Option<bool> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: Carbon returns a +1 CFArray of CFString-keyed dictionaries.
    let keys = unsafe {
        if CopySymbolicHotKeys(&mut raw) != 0 {
            return None;
        }
        CFRetained::from_raw(NonNull::new(raw)?)
    };
    let enabled = CFString::from_str("kHISymbolicHotKeyEnabled");
    let key = CFString::from_str("kHISymbolicHotKeyCode");
    let flags = CFString::from_str("kHISymbolicHotKeyModifiers");
    for entry in keys.iter() {
        if entry.get(&enabled)?.downcast_ref::<CFBoolean>()?.as_bool()
            && entry.get(&key)?.downcast_ref::<CFNumber>()?.as_i64()? == i64::from(code)
            && matches_modifiers(
                code,
                entry.get(&flags)?.downcast_ref::<CFNumber>()?.as_i64()?,
                mods,
            )
        {
            return Some(true);
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_thread_lookup_runs_inline_without_a_receiver() {
        let chord = keymap::parse_chord(&["char:a".into()]).unwrap();
        let owner = std::thread::current().id();
        let key = lookup(
            &chord,
            Some(owner),
            |marker, request| {
                assert_eq!(marker, std::thread::current().id());
                assert_eq!(request, &chord);
                Ok(12)
            },
            None,
        );
        assert_eq!(key.unwrap(), 12);
    }

    #[tokio::test]
    async fn daemon_quit_drops_a_queued_query_before_reading_any_metadata() {
        let (tx, rx) = channel::channel(1);
        let (reply, result) = mpsc::channel();
        tx.try_send(Query {
            chord: keymap::parse_chord(&["char:a".into()]).unwrap(),
            reply,
        })
        .unwrap();
        serve(std::future::ready(()), rx, |_| panic!("daemon is stopping")).await;
        assert!(matches!(
            result.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[tokio::test]
    async fn worker_returns_to_its_own_thread_after_metadata_lookup() {
        let (tx, rx) = channel::channel(1);
        let owner = std::thread::current().id();
        let writer = tokio::task::spawn_blocking(move || {
            assert_ne!(owner, std::thread::current().id());
            let chord = keymap::parse_chord(&["char:a".into()]).unwrap();
            request(&tx, &chord, Duration::from_secs(2)).unwrap()
        });
        let result = serve(writer, rx, |_| {
            assert_eq!(owner, std::thread::current().id());
            Ok(12)
        })
        .await
        .unwrap();
        assert_eq!(result, 12);
    }

    #[test]
    fn timeout_or_shutdown_cannot_queue_or_deliver_a_late_result() {
        let chord = keymap::parse_chord(&["char:a".into()]).unwrap();
        let (tx, mut rx) = channel::channel(1);
        assert!(request(&tx, &chord, Duration::ZERO).is_err());
        assert!(request(&tx, &chord, Duration::ZERO).is_err());
        let lost = rx.try_recv().unwrap();
        assert!(lost.reply.send(Ok(0)).is_err());
        drop(rx);
        assert!(request(&tx, &chord, Duration::ZERO).is_err());
    }

    #[test]
    fn function_shortcuts_are_distinct_from_unmodified_layout_keys() {
        let plain = Modifiers::default();
        let globe = Modifiers {
            function: true,
            ..plain
        };
        assert!(matches_modifiers(vk::ANSI_A, 0, plain));
        assert!(!matches_modifiers(vk::ANSI_A, 1 << 17, plain));
        assert!(matches_modifiers(vk::ANSI_A, 1 << 17, globe));
        assert!(!matches_modifiers(vk::ANSI_A, 0, globe));
        assert!(!matches_modifiers(vk::ANSI_A, 1 << 8, plain));
    }

    #[test]
    fn reserved_shortcuts_include_implicit_function_flags() {
        let control = Modifiers {
            control: true,
            ..Modifiers::default()
        };
        for code in [vk::LEFT_ARROW, vk::F5, vk::HOME] {
            assert!(matches_modifiers(code, 0x1000, control));
            assert!(matches_modifiers(code, 0x21000, control));
            assert!(!matches_modifiers(code, 0x21200, control));
        }
        assert!(!matches_modifiers(vk::ANSI_A, 0x21000, control));
    }

    #[test]
    fn layout_is_fresh_unique_and_direct() {
        assert_eq!(unique_key('a', |k| (k == 0).then_some('a')), Some(0));
        assert_eq!(unique_key('a', |k| (k == 12).then_some('a')), Some(12));
        assert_eq!(unique_key('a', |_| None), None);
        assert_eq!(unique_key('a', |_| Some('a')), None);
        assert_eq!(unique_key('a', |k| (k == vk::RETURN).then_some('a')), None);
    }
    #[test]
    fn no_unicode_shortcut_can_turn_into_key_zero() {
        assert!(prepare(&keymap::parse_chord(&["Cmd+é".into()]).unwrap()).is_err());
    }
}
