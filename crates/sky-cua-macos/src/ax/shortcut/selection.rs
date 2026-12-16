//! Read a single, consistent UTF-16 selection for shortcuts and insertion.
use super::*;
use crate::ax::element::as_single_range;

pub(super) fn read(focus: &AxElement, with_line: bool) -> Result<Selection, BackendError> {
    read_with(with_line, |names| focus.copy_multiple(&cf_strings(names)))
}

fn range_end((start, span): (isize, isize)) -> Result<isize, BackendError> {
    if start < 0 || span < 0 {
        return Err(unsupported());
    }
    start.checked_add(span).ok_or_else(unsupported)
}

fn read_with(
    with_line: bool,
    read: impl FnOnce(&[&str]) -> Result<Vec<Slot>, AxErr>,
) -> Result<Selection, BackendError> {
    // AX getters can run app code. Ask for the line first when a shortcut
    // needs it, then read the live range last. This batch is not atomic.
    const ATTRIBUTES: [&str; 4] = [
        "AXInsertionPointLineNumber",
        "AXNumberOfCharacters",
        "AXSelectedTextRanges",
        "AXSelectedTextRange",
    ];
    let names = if with_line {
        &ATTRIBUTES[..]
    } else {
        &ATTRIBUTES[1..]
    };
    let values = read(names).map_err(|error| ax_error(error, "editor selection"))?;
    let first_line = with_line && slot(&values, 0)?.and_then(integer) == Some(0);
    let offset = usize::from(with_line);
    let length = slot(&values, offset)?
        .and_then(integer)
        .ok_or_else(unsupported)?;
    // A null list can hide multiple selections. Ordinary shortcuts alone
    // can use the singular range if the attribute is explicitly unsupported.
    let ranges = values.get(offset + 1).ok_or_else(unsupported)?;
    let singular = slot(&values, offset + 2);
    let ranges = match ranges {
        Ok(value) => Some(value),
        Err(AxErr::ATTRIBUTE_UNSUPPORTED) => None,
        Err(error) => {
            if error.is_unsupported() {
                // Preserve a timeout, stale element or permission error on the required range.
                singular?;
            }
            if *error == AxErr::NO_VALUE {
                return Err(unsupported());
            }
            return Err(ax_error(*error, "editor selections"));
        }
    };
    let range = singular?.and_then(as_range).ok_or_else(unsupported)?;
    if length < 0 {
        return Err(unsupported());
    }
    let end = range_end(range)?;
    if let Some(value) = ranges {
        let single = as_single_range(value).ok_or_else(unsupported)?;
        range_end(single)?;
        if single != range {
            return Err(stale("editor selection changed"));
        }
    }
    // The two reads were valid on their own, but the caret may have
    // advanced while the app was answering the request.
    if end > length {
        return Err(stale("editor selection changed"));
    }
    Ok(Selection {
        range,
        length,
        first_line,
        confirmed_single: ranges.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start: isize) -> CFRetained<CFType> {
        range_value(start, 0)
    }

    fn range_value(start: isize, length: isize) -> CFRetained<CFType> {
        let mut range = CFRange::new(start, length);
        // SAFETY: AXValueCreate copies the matching CFRange during this call.
        unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&mut range).cast()) }
            .unwrap()
            .into()
    }

    fn ranges(start: isize) -> Slot {
        Ok(CFArray::from_retained_objects(&[range(start)])
            .as_opaque()
            .into())
    }

    fn sample(with_line: bool, plural: Slot, singular: isize) -> Result<Selection, BackendError> {
        sample_with_line(
            with_line.then(|| Ok(CFNumber::new_i64(0).into())),
            plural,
            singular,
        )
    }

    fn sample_with_line(
        line: Option<Slot>,
        plural: Slot,
        singular: isize,
    ) -> Result<Selection, BackendError> {
        read_with(line.is_some(), |names| {
            let mut values = Vec::new();
            let names = if let Some(line) = line {
                assert_eq!(names.first(), Some(&"AXInsertionPointLineNumber"));
                values.push(line);
                &names[1..]
            } else {
                names
            };
            assert_eq!(
                names,
                [
                    "AXNumberOfCharacters",
                    "AXSelectedTextRanges",
                    "AXSelectedTextRange"
                ]
            );
            values.extend([Ok(CFNumber::new_i64(9).into()), plural, Ok(range(singular))]);
            Ok(values)
        })
    }

    #[test]
    fn only_shortcuts_request_the_line_and_both_read_the_caret_last() {
        for with_line in [true, false] {
            let current = sample(with_line, ranges(3), 3).unwrap();
            assert_eq!(current.first_line, with_line);
            assert_eq!(current.range, (3, 0));
            let singular = sample(with_line, Err(AxErr::ATTRIBUTE_UNSUPPORTED), 3).unwrap();
            assert_ne!(current, singular);
            assert_eq!(current.range, singular.range);
            current.require_single().unwrap();
            assert_eq!(
                singular.require_single().unwrap_err().code,
                unsupported().code
            );
            current.check_insertion(&current).unwrap();
            assert_eq!(
                current.check_insertion(&singular).unwrap_err().code,
                "SnapshotStale"
            );
        }
    }

    #[test]
    fn losing_the_singleton_invalidates_a_matching_destination() {
        let start = sample(true, ranges(3), 3).unwrap();
        let end = sample(true, Err(AxErr::ATTRIBUTE_UNSUPPORTED), 0).unwrap();
        assert_eq!(
            start.verify(&end, (0, 0)).unwrap_err().code,
            "CuaActionOutcomeUnknown"
        );
        // An ordinary shortcut can still verify a consistent singular-only editor.
        let ordinary = sample(true, Err(AxErr::ATTRIBUTE_UNSUPPORTED), 3).unwrap();
        ordinary.verify(&end, (0, 0)).unwrap();
    }

    #[test]
    fn ambiguous_plural_errors_never_authorize_a_single_caret() {
        for with_line in [true, false] {
            assert_eq!(
                sample(with_line, Err(AxErr::NO_VALUE), 3).unwrap_err().code,
                unsupported().code
            );
        }
        // A missing list cannot mask a stale editor or timeout on the required range.
        for (plural, singular, expected) in [
            (
                AxErr::NO_VALUE,
                AxErr::CANNOT_COMPLETE,
                AxErr::CANNOT_COMPLETE,
            ),
            (
                AxErr::NOT_IMPLEMENTED,
                AxErr::INVALID_ELEMENT,
                AxErr::INVALID_ELEMENT,
            ),
            (
                AxErr::ACTION_UNSUPPORTED,
                AxErr::CANNOT_COMPLETE,
                AxErr::CANNOT_COMPLETE,
            ),
            (
                AxErr::INVALID_ELEMENT,
                AxErr::CANNOT_COMPLETE,
                AxErr::INVALID_ELEMENT,
            ),
        ] {
            let result = read_with(false, |_| {
                Ok(vec![
                    Ok(CFNumber::new_i64(9).into()),
                    Err(plural),
                    Err(singular),
                ])
            });
            assert_eq!(result.unwrap_err().code, ax_error(expected, "test").code);
        }
    }

    #[test]
    fn only_a_confirmed_first_line_permits_control_a() {
        for line in [
            Err(AxErr::ATTRIBUTE_UNSUPPORTED),
            Err(AxErr::NO_VALUE),
            Ok(CFNumber::new_i64(1).into()),
            Ok(cf_string("invalid").into()),
        ] {
            let current = sample_with_line(Some(line), ranges(3), 3).unwrap();
            assert!(!current.first_line);
            assert!(current.destination(Shortcut::ControlA).is_none());
        }
        let error = sample_with_line(Some(Err(AxErr::CANNOT_COMPLETE)), ranges(3), 3).unwrap_err();
        assert_eq!(error.code, ax_error(AxErr::CANNOT_COMPLETE, "test").code);
    }

    #[test]
    fn disagreeing_ranges_are_stale_even_at_the_requested_destination() {
        for with_line in [true, false] {
            for (plural, singular) in [(0, 3), (3, 0)] {
                let error = sample(with_line, ranges(plural), singular).unwrap_err();
                assert_eq!(error.code, "SnapshotStale");
            }
        }
    }

    #[test]
    fn invalid_or_multiple_ranges_never_authorize_an_edit() {
        let multiple = CFArray::from_retained_objects(&[range(3), range(3)]);
        let invalid = CFArray::from_retained_objects(&[CFNumber::new_i64(3)]);
        for with_line in [true, false] {
            for value in [multiple.as_opaque(), invalid.as_opaque()] {
                let error = sample(with_line, Ok(value.into()), 3).unwrap_err();
                assert_eq!(error.code, unsupported().code);
            }
            assert_eq!(
                sample(with_line, ranges(-1), -1).unwrap_err().code,
                unsupported().code
            );
            assert_eq!(
                sample(with_line, ranges(-1), 3).unwrap_err().code,
                unsupported().code
            );
            assert!(read_with(with_line, |_| Ok(vec![])).is_err());
        }
    }

    #[test]
    fn a_valid_range_beyond_the_earlier_count_is_stale() {
        for with_line in [true, false] {
            assert_eq!(
                sample(with_line, ranges(10), 10).unwrap_err().code,
                "SnapshotStale"
            );
        }
        for (count, start, span) in [(-1, 0, 0), (9, -1, 0), (9, 0, -1), (9, isize::MAX, 1)] {
            let error = read_with(false, |_| {
                Ok(vec![
                    Ok(CFNumber::new_i64(count).into()),
                    Err(AxErr::ATTRIBUTE_UNSUPPORTED),
                    Ok(range_value(start, span)),
                ])
            })
            .unwrap_err();
            assert_eq!(error.code, unsupported().code);
        }
    }

    #[test]
    fn selection_errors_keep_their_disposition() {
        for with_line in [true, false] {
            for error in [
                AxErr::CANNOT_COMPLETE,
                AxErr::INVALID_ELEMENT,
                AxErr::FAILURE,
                AxErr::ACTION_UNSUPPORTED,
                AxErr::NOT_IMPLEMENTED,
            ] {
                let expected = ax_error(error, "test").code;
                assert_eq!(sample(with_line, Err(error), 3).unwrap_err().code, expected);
                assert_eq!(
                    read_with(with_line, |_| Err(error)).unwrap_err().code,
                    expected
                );
            }
        }
    }
}
