//! Verified insertion into an inactive application's existing key editor.
//! The process route sends one key pair. Check the recipient and exact result
//! before constructing the next pair. Never send more after cancellation.
use super::*;
use crate::ax::background::background_unavailable;
use crate::ax::target::Observation;

fn unavailable() -> BackendError {
    background_unavailable(
        "Expected a writable inactive text area with one observed selection and plain text",
    )
}

enum Insert {
    Text(String),
    Key(String),
}

impl Insert {
    fn value(&self) -> &str {
        match self {
            Self::Text(text) | Self::Key(text) => text,
        }
    }

    fn check_layout(&self) -> Result<(), BackendError> {
        if let Self::Key(key) = self {
            direct_letter(key, input::layout::prepare)?;
        }
        Ok(())
    }

    fn prepare(&self, pid: i32) -> Result<impl FnOnce() + use<>, BackendError> {
        let (code, units) = match self {
            Self::Text(text) => (0, Some(text.encode_utf16().collect::<Vec<_>>())),
            Self::Key(key) => (direct_letter(key, input::layout::prepare)?, None),
        };
        input::process_pair(pid, code, 0, units.as_deref())
    }
}

fn direct_letter(
    key: &str,
    translate: impl FnOnce(&keymap::KeyChord) -> Result<keymap::KeyChord, BackendError>,
) -> Result<u16, BackendError> {
    let literal = keymap::parse_chord(&[format!("char:{key}")])?;
    let physical = keymap::parse_chord(&[key.to_owned()])?;
    if translate(&literal).is_ok_and(|key| key == physical)
        && let Some(KeyTarget::VirtualKey(code)) = physical.key
    {
        return Ok(code);
    }
    Err(background_unavailable(
        "Cannot verify this letter on the current keyboard layout",
    ))
}

fn plan(text: &str, key: bool) -> Result<Vec<Insert>, BackendError> {
    if key {
        if text.len() != 1 || !text.as_bytes()[0].is_ascii_lowercase() {
            return Err(background_unavailable(
                "Only an unmodified lowercase letter has a verified key route",
            ));
        }
        return Ok(vec![Insert::Key(text.to_owned())]);
    }
    let pieces = input::plain_segments(text).ok_or_else(unavailable)?;
    if pieces.is_empty() || pieces.len() > 12 {
        return Err(background_unavailable(
            "Expected one to twelve short plain text segments without control characters",
        ));
    }
    Ok(pieces.into_iter().map(Insert::Text).collect())
}

fn read_error(error: AxErr) -> BackendError {
    if error.is_unsupported() {
        unavailable()
    } else {
        ax_error(error, "verifying the inactive editor")
    }
}

fn contents(focus: &AxElement) -> Result<Vec<u16>, BackendError> {
    let value = focus
        .copy_attribute(&cf_string("AXValue"))
        .map_err(read_error)?;
    as_string(&value)
        .map(|s| s.encode_utf16().collect())
        .ok_or_else(unavailable)
}

impl AxRuntime {
    pub(in crate::ax) async fn strict_insert(
        &self,
        request: &ActionRequest,
        observed: Observation,
        text: &str,
        key: bool,
    ) -> Result<ActionOutcome, BackendError> {
        let operations = plan(text, key)?;
        let pid = observed.window.pid;
        let request = request.clone();
        let ax = self.clone();
        let writing = Arc::new(AtomicBool::new(false));
        let sent = writing.clone();
        let result = self
            .inner
            .lanes
            .run(pid, Duration::from_secs(4), move |context, guard| {
                observed.shortcut.require_unprotected()?;
                let Snapshot::Editor {
                    ref focus,
                    ref selection,
                    process,
                    ..
                } = observed.shortcut
                else {
                    return Err(unavailable());
                };
                let front = windows::front_process_pid()
                    .filter(|p| *p != pid)
                    .ok_or_else(unavailable)?;
                // Reading an AX value can run application code. Check who
                // would receive the next event after the final value read.
                let recipient =
                    || check_recipient(context, guard, &observed.scope.root, focus, process, front);
                let check_selection = |expected: &Selection| -> Result<(), BackendError> {
                    let actual = super::selection(focus)?;
                    // Wrapping can change AXInsertionPointLineNumber without a redirect.
                    if actual.range != expected.range || actual.length != expected.length {
                        return Err(stale("editor selection changed"));
                    }
                    recipient()
                };
                let verify = || -> Result<(), BackendError> {
                    recipient()?;
                    if !native_editor_path(focus, &observed.scope.root, guard)? {
                        return Err(unavailable());
                    }
                    if observed.validate(context, guard, Some(focus), None)? != Some(pid)
                        || !eligible(focus)?
                    {
                        return Err(stale("editor, selection or window changed"));
                    }
                    if !focus
                        .is_settable(&cf_string("AXSelectedText"))
                        .map_err(read_error)?
                    {
                        return Err(unavailable());
                    }
                    check_permissions(permissions::status())?;
                    recipient()
                };
                operations[0].check_layout()?;
                input::check_keyboard().map_err(|e| background_unavailable(&e.message))?;
                verify()?;
                check_selection(selection)?;
                if selection.length > 4096 {
                    return Err(unavailable());
                }
                let mut value = contents(focus)?;
                if value.len() != selection.length as usize {
                    return Err(unavailable());
                }
                let mut expected = selection.clone();
                for step in &operations {
                    ax.observation(&request)?
                        .ok_or_else(|| stale("editor observation expired"))?;
                    // Layout resolution can wait for the main thread. Verify
                    // ownership, contents and selection after that last wait.
                    let post = step.prepare(pid)?;
                    verify()?;
                    if contents(focus)? != value {
                        return Err(stale("editor content changed"));
                    }
                    check_selection(&expected)?;
                    let start = expected.range.0 as usize;
                    let end = start + expected.range.1 as usize;
                    let replacement = step.value().encode_utf16();
                    let next = start + replacement.clone().count();
                    value.splice(start..end, replacement);
                    expected.range = (next as isize, 0);
                    expected.length = value.len() as isize;
                    check_permissions(permissions::status())?;
                    input::check_keyboard().map_err(|e| background_unavailable(&e.message))?;
                    guard.begin_write()?;
                    sent.store(true, Ordering::SeqCst);
                    guard.ensure_wanted()?;
                    post();
                    std::thread::sleep(Duration::from_millis(80));
                    verify()?;
                    if contents(focus)? != value {
                        return Err(unknown());
                    }
                    check_selection(&expected)?;
                }
                Ok(crate::ax::actions::success(
                    "Verified insertion in the observed inactive editor.".into(),
                ))
            })
            .await;
        match result {
            Err(_) if writing.load(Ordering::SeqCst) => Err(BackendError::new(
                BackendErrorCode::CuaActionOutcomeUnknown,
                "One or more key pairs may have reached the editor. Observe again before continuing.",
            )),
            Err(e) if e.code == BackendErrorCode::ActionUnsupportedForEnvironment.as_str() => {
                Err(background_unavailable(&e.message))
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_verified_direct_unmodified_letter_can_be_posted() {
        assert!(direct_letter("x", |_| Err(unavailable())).is_err());
        for other in ["y", "shift+x"] {
            assert!(direct_letter("x", |_| keymap::parse_chord(&[other.into()])).is_err());
        }
        let result = direct_letter("x", |chord| {
            assert_eq!(chord.key, Some(KeyTarget::Layout('x')));
            keymap::parse_chord(&["x".into()])
        });
        assert_eq!(result.unwrap(), keymap::ansi_character_key('x').unwrap());
    }

    #[test]
    fn text_rejects_non_insertion_commands_before_the_prefix() {
        for text in [
            "",
            "prefix\n",
            "prefix\t",
            "prefix\r",
            "prefix\0",
            "prefix\u{f728}",
            &"x".repeat(241),
        ] {
            assert!(plan(text, false).is_err());
        }
        let text = format!("{}🌙end", "x".repeat(19));
        let pieces = plan(&text, false).unwrap();
        assert_eq!(pieces.len(), 2);
        assert_eq!(pieces[1].value(), "🌙end");
    }

    #[test]
    fn unmodified_letter_is_a_single_process_key() {
        for key in ["", "A", "cmd+x", "0", "é", "return"] {
            assert!(plan(key, true).is_err());
        }
        assert!(matches!(
            plan("x", true).unwrap().as_slice(),
            [Insert::Key(_)]
        ));
    }
}
