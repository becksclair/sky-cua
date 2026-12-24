//! Fields this process has seen as protected.
//!
//! A page can show a password by turning its field into an ordinary text field.
//! macOS then reports that field as unprotected, but it is still the same
//! Accessibility element and still holds a password.
use std::collections::{HashSet, VecDeque};
use std::hash::Hash;
use std::sync::{LazyLock, Mutex, PoisonError};

use super::ProtectionState;
use super::element::AxElement;

/// Far more password fields than one session shows. The oldest leave first.
const REMEMBERED: usize = 4096;

static SEEN: LazyLock<Mutex<Seen<AxElement>>> = LazyLock::new(Mutex::default);

/// The protection to act on: what macOS reports now, unless this element was
/// protected before. Comparing elements is local and sends no messages.
pub(crate) fn settle(element: &AxElement, reported: ProtectionState) -> ProtectionState {
    SEEN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .settle(element, reported)
}

struct Seen<T> {
    members: HashSet<T>,
    order: VecDeque<T>,
}

impl<T> Default for Seen<T> {
    fn default() -> Self {
        Self {
            members: HashSet::new(),
            order: VecDeque::new(),
        }
    }
}

impl<T: Clone + Eq + Hash> Seen<T> {
    fn settle(&mut self, element: &T, reported: ProtectionState) -> ProtectionState {
        if self.members.contains(element) {
            return ProtectionState::Protected;
        }
        if reported == ProtectionState::Protected {
            if self.order.len() == REMEMBERED
                && let Some(oldest) = self.order.pop_front()
            {
                self.members.remove(&oldest);
            }
            self.members.insert(element.clone());
            self.order.push_back(element.clone());
        }
        reported
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ProtectionState::{Protected, Unknown, Unprotected};

    #[test]
    fn a_field_seen_as_protected_stays_protected_when_shown() {
        // Two references to one application element compare equal, as two
        // reads of one field do. No process needs to exist.
        let field = || AxElement::application(i32::MAX - 1);
        let other = AxElement::application(i32::MAX - 2);

        assert_eq!(settle(&field(), Unprotected), Unprotected);
        assert_eq!(settle(&field(), Unknown), Unknown);
        assert_eq!(settle(&field(), Protected), Protected);
        assert_eq!(settle(&field(), Unprotected), Protected);
        assert_eq!(settle(&field(), Unknown), Protected);
        assert_eq!(settle(&other, Unprotected), Unprotected);
    }

    #[test]
    fn the_oldest_field_leaves_first() {
        let mut seen = Seen::default();
        for field in 0..=REMEMBERED {
            seen.settle(&field, Protected);
            seen.settle(&field, Protected);
        }
        assert_eq!(seen.settle(&0, Unprotected), Unprotected);
        assert_eq!(seen.settle(&1, Unprotected), Protected);
        assert_eq!(seen.members.len(), REMEMBERED);
        assert_eq!(seen.order.len(), REMEMBERED);
    }
}
