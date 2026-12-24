//! Fields this process has seen as secure text fields.
//!
//! A page can show a password by turning its field into an ordinary text field.
//! macOS then reports that field as unprotected, but it is still the same
//! Accessibility element and still holds a password.
//!
//! Every attribute read reports here, so a field counts as seen no matter which
//! caller read it. `AXContainsProtectedContent` does not count: an application
//! that clears that flag says that its text is no longer protected.
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{LazyLock, Mutex, PoisonError};

use objc2_core_foundation::{CFString, CFType};

use super::element::AxElement;
use super::vocab;

/// Far more password fields than one session shows.
const REMEMBERED: usize = 4096;

static SEEN: LazyLock<Mutex<Seen<AxElement>>> = LazyLock::new(Mutex::default);

/// Remembers `element` if this value of this attribute makes it a secure field.
pub(crate) fn note(element: &AxElement, attribute: &CFString, value: &CFType) {
    let secure = value
        .downcast_ref::<CFString>()
        .is_some_and(|value| value.length() == 17 && vocab::is_secure(Some(&value.to_string())));
    if secure && attribute.to_string() == "AXSubrole" {
        SEEN.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(element.clone());
    }
}

/// Whether `element` was ever a secure field. Local, sends no messages.
pub(crate) fn was_secure(element: &AxElement) -> bool {
    SEEN.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .last_seen
        .contains_key(element)
}

struct Seen<T> {
    last_seen: HashMap<T, u64>,
    clock: u64,
}

impl<T> Default for Seen<T> {
    fn default() -> Self {
        Self {
            last_seen: HashMap::new(),
            clock: 0,
        }
    }
}

impl<T: Clone + Eq + Hash> Seen<T> {
    /// Drops the field that was read as secure longest ago when full.
    fn insert(&mut self, element: T) {
        self.clock += 1;
        self.last_seen.insert(element, self.clock);
        if self.last_seen.len() > REMEMBERED
            && let Some(oldest) = self.last_seen.iter().min_by_key(|(_, seen)| **seen)
        {
            let oldest = oldest.0.clone();
            self.last_seen.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::element::cf_string;
    use super::*;

    #[test]
    fn only_a_secure_subrole_is_remembered() {
        // Two references to one application element compare equal, as two
        // reads of one field do. No process needs to exist.
        let field = || AxElement::application(i32::MAX - 1);
        let subrole = cf_string("AXSubrole");

        note(&field(), &subrole, &cf_string("AXSearchField"));
        note(
            &field(),
            &cf_string("AXValue"),
            &cf_string("AXSecureTextField"),
        );
        assert!(!was_secure(&field()));

        note(&field(), &subrole, &cf_string("AXSecureTextField"));
        note(&field(), &subrole, &cf_string("AXSearchField"));
        assert!(was_secure(&field()));
        assert!(!was_secure(&AxElement::application(i32::MAX - 2)));
    }

    #[test]
    fn a_field_read_again_outlives_older_ones() {
        let mut seen = Seen::default();
        for field in 0..REMEMBERED {
            seen.insert(field);
        }
        seen.insert(0);
        seen.insert(REMEMBERED);
        assert!(seen.last_seen.contains_key(&0));
        assert!(!seen.last_seen.contains_key(&1));
        assert_eq!(seen.last_seen.len(), REMEMBERED);
    }
}
