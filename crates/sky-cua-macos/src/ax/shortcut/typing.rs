//! Evidence needed to keep typing across a Return or Tab. No event is
//! repeated here. The first responder and protection are checked around
//! each edit, and no document content leaves this AX job.
use super::*;
use crate::ax::element::cf_range;

/// An ordinary key can act on a control without a readable selection.
/// In that case the caller may post the first event but never a suffix.
pub(in crate::ax) fn typing_selection(
    focus: &AxElement,
) -> Result<Option<Selection>, BackendError> {
    match selection::read(focus, false) {
        Ok(value) => Ok(value.confirmed_single.then_some(value)),
        Err(error) if error.code == BackendErrorCode::ActionUnsupportedForEnvironment.as_str() => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

impl Selection {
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
        let expected = self.after_inserting(count)?;
        let deadline = Instant::now() + Duration::from_millis(160);
        loop {
            let actual = selection::read(focus, false)?;
            if actual != *self {
                expected.check_insertion(&actual)?;
                break;
            }
            if Instant::now() >= deadline {
                return Err(unknown());
            }
            std::thread::sleep(Duration::from_millis(8));
            confirm()?;
        }
        // A caret move alone might be navigation. Read only the new range.
        confirm()?;
        let range = cf_range(self.range.0, count).ok_or_else(unknown)?;
        let data = focus
            .copy_parameterized_attribute(&cf_string("AXStringForRange"), &range)
            .map_err(|_| unknown())?;
        confirm()?;
        check_units(&data, units)?;
        expected.check_insertion(&selection::read(focus, false)?)?;
        if Instant::now() > deadline {
            return Err(unknown());
        }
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
