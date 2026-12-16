//! Evidence needed to keep typing across a Return or Tab. No event is
//! repeated here. The first responder and protection are checked around
//! each edit, and no document content leaves this AX job.
use super::*;
use crate::ax::element::cf_range;

const EDIT_WAIT: Duration = Duration::from_millis(160);

pub(in crate::ax) fn typing_selection(focus: &AxElement) -> Result<Selection, BackendError> {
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

impl Selection {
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
        let start = Instant::now();
        self.wait_for_edit(
            expected,
            || typing_selection(focus),
            || {
                if start.elapsed() >= EDIT_WAIT {
                    return Err(unknown());
                }
                std::thread::sleep(Duration::from_millis(8));
                confirm()
            },
        )
    }

    fn all(&self) -> Self {
        Self {
            range: (0, self.length),
            ..self.clone()
        }
    }

    // Cmd+A is posted asynchronously too. Do not start a replacement at a
    // stale caret, even when the editor still has focus.
    pub(in crate::ax) fn wait_for_select_all(
        &self,
        focus: &AxElement,
        confirm: impl Fn() -> Result<(), BackendError>,
    ) -> Result<Self, BackendError> {
        self.wait_for_selection(focus, self.all(), confirm)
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

    pub(in crate::ax) fn wait_for_insertion(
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
