//! Evidence of plain input and of edits across a Return or Tab. No event is
//! repeated here. The first responder and protection are checked around
//! each edit, and no document content leaves this AX job.
use super::*;
use crate::element::cf_range;

const EDIT_WAIT: Duration = Duration::from_millis(160);

pub(crate) fn typing_selection(focus: &AxElement) -> Result<Selection, BackendError> {
    let single = || {
        BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "To continue past Return or Tab the editor must expose a single selection.",
        )
    };
    let value = selection::read(focus, false).map_err(|error| {
        if error.code == BackendErrorCode::ActionUnsupportedForEnvironment.as_str() {
            single()
        } else {
            error
        }
    })?;
    value.confirmed_single.then_some(value).ok_or_else(single)
}

/// The count and range of the field that a replacement will select. The
/// field need not list its selections: the final count and caret can still
/// disprove delivery, though never authorize a verified effect.
pub(crate) fn field_selection(focus: &AxElement) -> Result<Selection, BackendError> {
    selection::read(focus, false).map_err(|error| {
        if error.code == BackendErrorCode::ActionUnsupportedForEnvironment.as_str() {
            BackendError::new(
                BackendErrorCode::ActionUnsupportedForEnvironment,
                "To confirm a physical replacement the field must expose its character count and selection.",
            )
        } else {
            error
        }
    })
}

/// Only check a plain insertion at an observed, writable native field.
/// The primary caret cannot rule out other selections. It can disprove
/// delivery, but never authorizes a suffix or a verified effect.
pub(crate) fn plain_field(
    focus: &AxElement,
    root: &AxElement,
    guard: &JobGuard<'_>,
) -> Result<Option<Selection>, BackendError> {
    use crate::ownership::optional_attribute;
    let role = optional_attribute("AXRole", focus.copy_attribute(&cf_string("AXRole")))?;
    if role.as_deref().and_then(as_string).as_deref() != Some("AXTextField")
        || optional_attribute("AXValue", focus.is_settable(&cf_string("AXValue")))? != Some(true)
        || !native_editor_path(focus, root, guard)?
    {
        return Ok(None);
    }
    match selection::read(focus, false) {
        Ok(before) => Ok((before.range.1 == 0).then_some(before)),
        Err(error) if error.code == BackendErrorCode::ActionUnsupportedForEnvironment.as_str() => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn poll_editor(
    confirm: impl Fn() -> Result<(), BackendError>,
) -> impl Fn() -> Result<(), BackendError> {
    let start = Instant::now();
    move || {
        if start.elapsed() >= EDIT_WAIT {
            return Err(unknown());
        }
        std::thread::sleep(Duration::from_millis(8));
        confirm()
    }
}

impl Selection {
    pub(crate) fn wait_for_plain_text(
        &self,
        focus: &AxElement,
        units: usize,
        confirm: impl Fn() -> Result<(), BackendError>,
    ) -> Result<(), BackendError> {
        self.check_plain(
            units,
            || selection::read(focus, false),
            poll_editor(confirm),
        )
    }

    fn check_plain(
        &self,
        units: usize,
        mut read: impl FnMut() -> Result<Self, BackendError>,
        mut wait: impl FnMut() -> Result<(), BackendError>,
    ) -> Result<(), BackendError> {
        let expected = self.after_inserting(isize::try_from(units).map_err(|_| unknown())?)?;
        // Text outside a replaced selection stays.
        let kept = self.length - self.range.1;
        loop {
            let actual = read()?;
            if self.confirmed_single != actual.confirmed_single {
                return Err(unknown());
            }
            if (actual.range, actual.length) == (expected.range, expected.length) {
                return Ok(());
            }
            // Nothing has arrived yet, not even a deletion of the selection.
            if actual == *self {
                wait()?;
                continue;
            }
            // A native field may select an inline completion after what
            // was typed. Exclude only the selected suffix from its length.
            let (caret, selected) = actual.range;
            let length = actual.length - selected;
            if units > 0 && caret == expected.range.0 && length == expected.length {
                return Ok(());
            }
            // The final edit can still be queued behind a visible prefix.
            // Never count a selection change or just a caret move as entry.
            let added = length - kept;
            if added < 0
                || (selected > 0 && added == 0)
                || length >= expected.length
                || caret != self.range.0 + added
            {
                return Err(unknown());
            }
            wait()?;
        }
    }

    // Poll only the exact old state. A third state, a changed recipient or
    // an unreadable selection ends the operation immediately.
    fn wait_for_edit(
        &self,
        expected: Self,
        mut read: impl FnMut() -> Result<Self, BackendError>,
        mut wait: impl FnMut() -> Result<(), BackendError>,
    ) -> Result<Self, BackendError> {
        loop {
            let actual = read()?;
            if actual != *self || expected == *self {
                expected.check_insertion(&actual)?;
                return Ok(expected);
            }
            wait()?;
        }
    }

    fn wait_for_selection(
        &self,
        focus: &AxElement,
        expected: Self,
        confirm: impl Fn() -> Result<(), BackendError>,
    ) -> Result<Self, BackendError> {
        self.wait_for_edit(expected, || typing_selection(focus), poll_editor(confirm))
    }

    fn all(&self) -> Self {
        Self {
            range: (0, self.length),
            ..self.clone()
        }
    }

    // Cmd+A is posted asynchronously too. Do not start a replacement at a
    // stale caret, even when the editor still has focus.
    pub(crate) fn wait_for_select_all(
        &self,
        focus: &AxElement,
        confirm: impl Fn() -> Result<(), BackendError>,
    ) -> Result<Self, BackendError> {
        if self.confirmed_single {
            return self.wait_for_selection(focus, self.all(), confirm);
        }
        self.wait_for_state(
            self.all(),
            || selection::read(focus, false),
            poll_editor(confirm),
        )
    }

    // A field that lists no selections must keep reporting none.
    fn wait_for_state(
        &self,
        expected: Self,
        mut read: impl FnMut() -> Result<Self, BackendError>,
        mut wait: impl FnMut() -> Result<(), BackendError>,
    ) -> Result<Self, BackendError> {
        loop {
            let actual = read()?;
            if actual == expected {
                return Ok(expected);
            }
            if actual != *self {
                return Err(unknown());
            }
            wait()?;
        }
    }

    fn after_inserting(&self, count: isize) -> Result<Self, BackendError> {
        let (start, span) = self.range;
        let next = start.checked_add(count).ok_or_else(unknown)?;
        let length = (self.length - span)
            .checked_add(count)
            .ok_or_else(unknown)?;
        Ok(Self {
            range: (next, 0),
            length,
            first_line: false,
            confirmed_single: true,
        })
    }

    pub(crate) fn wait_for_insertion(
        &self,
        focus: &AxElement,
        units: &[u16],
        confirm: impl Fn() -> Result<(), BackendError>,
    ) -> Result<Self, BackendError> {
        let count = isize::try_from(units.len()).map_err(|_| unknown())?;
        let expected = self.wait_for_selection(focus, self.after_inserting(count)?, &confirm)?;
        // A caret move alone might be navigation. Read only the new range.
        confirm()?;
        let range = cf_range(self.range.0, count).ok_or_else(unknown)?;
        let data = focus
            .copy_parameterized_attribute(&cf_string("AXStringForRange"), &range)
            .map_err(|_| unknown())?;
        confirm()?;
        check_units(&data, units)?;
        expected.check_insertion(&selection::read(focus, false)?)?;
        Ok(expected)
    }
}

fn check_units(value: &CFType, units: &[u16]) -> Result<(), BackendError> {
    let text = value
        .downcast_ref::<objc2_core_foundation::CFString>()
        .ok_or_else(unknown)?;
    let wanted = String::from_utf16(units).map_err(|_| unknown())?;
    if text != &*cf_string(&wanted) {
        return Err(unknown());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_line_field_must_advance_by_the_whole_insertion() {
        let after = |n: isize| Selection {
            range: (10 + n, 0),
            length: 13 + n,
            first_line: false,
            confirmed_single: false,
        };
        let before = after(0);
        // Typing "git" may display git[hub.com]. The additional selection
        // is the suggested suffix and must not hide a missing character.
        let completion = |n: isize| Selection {
            range: (10 + n, 7),
            length: 13 + n + 7,
            ..after(n)
        };
        before
            .check_plain(3, || Ok(completion(3)), || Err(unknown()))
            .unwrap();
        assert!(
            before
                .check_plain(3, || Ok(completion(2)), || Err(unknown()))
                .is_err()
        );
        let mut suggestions = [completion(1), completion(2), completion(3)].into_iter();
        before
            .check_plain(3, || Ok(suggestions.next().unwrap()), || Ok(()))
            .unwrap();
        let mut delayed = [after(0), after(20), after(40), after(47)].into_iter();
        before
            .check_plain(47, || Ok(delayed.next().unwrap()), || Ok(()))
            .unwrap();
        assert!(delayed.next().is_none());
        for actual in [
            after(0),
            after(20),
            after(48),
            Selection {
                range: (13, 0),
                ..after(0)
            },
            Selection {
                range: (57, 0),
                ..after(20)
            },
            Selection {
                confirmed_single: true,
                ..after(47)
            },
        ] {
            assert!(
                before
                    .check_plain(47, || Ok(actual.clone()), || Err(unknown()))
                    .is_err()
            );
        }
        assert!(
            before
                .check_plain(47, || Err(unknown()), || panic!("retried failed read"))
                .is_err()
        );
    }

    #[test]
    fn delayed_select_all_must_settle_before_the_first_replacement() {
        let before = Selection {
            range: (5, 0),
            length: 10,
            first_line: false,
            confirmed_single: true,
        };
        let mut states = [before.clone(), before.clone(), before.all()].into_iter();
        let mut waits = 0;
        let baseline = before
            .wait_for_edit(
                before.all(),
                || Ok(states.next().unwrap()),
                || {
                    waits += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(waits, 2);
        let first = baseline.after_inserting(3).unwrap();
        assert_eq!((first.range, first.length), ((3, 0), 3));

        // Missing acknowledgement and unrelated changes both withhold the replacement.
        assert!(
            before
                .wait_for_edit(before.all(), || Ok(before.clone()), || Err(unknown()))
                .is_err()
        );
        let other = Selection {
            range: (0, 9),
            length: 9,
            ..before.clone()
        };
        assert!(
            before
                .wait_for_edit(
                    before.all(),
                    || Ok(other.clone()),
                    || panic!("never retry a different selection")
                )
                .is_err()
        );
        let empty = Selection {
            range: (0, 0),
            length: 0,
            ..before
        };
        empty
            .wait_for_edit(
                empty.all(),
                || Ok(empty.clone()),
                || panic!("already selected"),
            )
            .unwrap();
    }

    #[test]
    fn a_replacement_must_show_its_whole_length_and_caret() {
        for listed in [true, false] {
            let field = Selection {
                range: (0, 9),
                length: 9,
                first_line: false,
                confirmed_single: listed,
            };
            let typed = |n: isize| Selection {
                range: (n, 0),
                length: n,
                ..field.clone()
            };
            // Still selected, then a prefix, then the whole replacement.
            let mut late = [field.clone(), typed(4), typed(7)].into_iter();
            field
                .check_plain(7, || Ok(late.next().unwrap()), || Ok(()))
                .unwrap();
            assert!(late.next().is_none());

            // Dropped keys leave the selection. Time runs out, nothing repeats.
            let mut waits = 0;
            let error = field
                .check_plain(
                    7,
                    || Ok(field.clone()),
                    || {
                        waits += 1;
                        if waits < 3 { Ok(()) } else { Err(unknown()) }
                    },
                )
                .unwrap_err();
            assert_eq!(error.code, "CuaActionOutcomeUnknown");
            assert_eq!(waits, 3);

            // An insertion at the old caret, a short or long result, or a
            // different selection never confirms the replacement.
            for actual in [
                Selection {
                    range: (7, 0),
                    length: 16,
                    ..field.clone()
                },
                typed(6),
                typed(8),
                Selection {
                    range: (3, 0),
                    length: 7,
                    ..field.clone()
                },
                Selection {
                    confirmed_single: !listed,
                    ..typed(7)
                },
            ] {
                let result = field.check_plain(7, || Ok(actual.clone()), || Err(unknown()));
                assert!(result.is_err(), "{actual:?}");
            }

            // Deleting the selection must be seen, never assumed from it.
            let mut deleted = [field.clone(), typed(0)].into_iter();
            field
                .check_plain(0, || Ok(deleted.next().unwrap()), || Ok(()))
                .unwrap();
            assert!(
                field
                    .check_plain(0, || Ok(field.clone()), || Err(unknown()))
                    .is_err()
            );

            // An unexpected shrunk selection fails immediately without waiting.
            let shrunk = Selection {
                range: (0, 4),
                length: 4,
                ..field.clone()
            };
            for units in [0, 7] {
                assert!(
                    field
                        .check_plain(
                            units,
                            || Ok(shrunk.clone()),
                            || panic!("waited on shrunk selection")
                        )
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn an_unlisted_selection_must_settle_on_the_whole_text() {
        let caret = Selection {
            range: (5, 0),
            length: 9,
            first_line: false,
            confirmed_single: false,
        };
        let mut states = [caret.clone(), caret.clone(), caret.all()].into_iter();
        let mut waits = 0;
        let baseline = caret
            .wait_for_state(
                caret.all(),
                || Ok(states.next().unwrap()),
                || {
                    waits += 1;
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!((baseline.range, baseline.length, waits), ((0, 9), 9, 2));

        // Select All never arriving, or any third state, withholds typing.
        assert!(
            caret
                .wait_for_state(caret.all(), || Ok(caret.clone()), || Err(unknown()))
                .is_err()
        );
        for other in [
            Selection {
                range: (0, 4),
                ..caret.clone()
            },
            Selection {
                confirmed_single: true,
                ..caret.all()
            },
        ] {
            assert!(
                caret
                    .wait_for_state(
                        caret.all(),
                        || Ok(other.clone()),
                        || panic!("never wait on a different state")
                    )
                    .is_err()
            );
        }
    }

    #[test]
    fn continuing_requires_the_exact_edit_and_single_utf16_caret() {
        let initial = Selection {
            range: (5, 3),
            length: 10,
            first_line: false,
            confirmed_single: true,
        };
        let expected = initial.after_inserting(2).unwrap();
        assert_eq!(expected.range, (7, 0));
        assert_eq!(expected.length, 9);
        let newline = expected.after_inserting(1).unwrap();
        assert_eq!((newline.range, newline.length), ((8, 0), 10));
        assert!(newline.check_insertion(&expected).is_err());
        assert!(
            newline
                .check_insertion(&Selection {
                    length: 9,
                    ..newline.clone()
                })
                .is_err()
        );
        assert!(
            newline
                .check_insertion(&Selection {
                    confirmed_single: false,
                    ..newline.clone()
                })
                .is_err()
        );
        assert!(
            Selection {
                length: isize::MAX,
                range: (5, 0),
                ..initial
            }
            .after_inserting(1)
            .is_err()
        );
        let units: Vec<_> = "🦀".encode_utf16().collect();
        check_units(&cf_string("🦀"), &units).unwrap();
        check_units(&cf_string("\n"), &[10]).unwrap();
        for other in ["x", "", "\t", "\n\n"] {
            assert!(check_units(&cf_string(other), &[10]).is_err());
        }
        assert!(check_units(&CFNumber::new_i64(10), &[10]).is_err());
    }
}
