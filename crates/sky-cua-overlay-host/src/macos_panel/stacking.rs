//! When the panels are re-ordered to keep them directly above their stacking
//! target.
//!
//! Ordering the panels directly above a target with a sheet or an attached
//! child window puts them above those windows too (observed on macOS 26.6):
//! the window server keeps such windows between the target and the panels.
//! Re-ordering cannot move them, so a window that is still between after a
//! re-order was made for it is left there. Nothing assumes which windows are
//! attached; only a re-order that left the same windows between proves it.

use super::display::Placement;

#[derive(Debug, Default)]
pub(super) struct StackingRepair {
    /// The windows between the target and the panels that the last re-order
    /// was made for.
    repaired_over: Option<Vec<u32>>,
}

impl StackingRepair {
    /// Whether the panels must be ordered in again, given where they are now.
    /// `None` is an unknown placement, such as a target that is not on
    /// screen, which leaves the panels where they are.
    pub(super) fn needs_order(&mut self, placement: Option<Placement>) -> bool {
        match placement {
            Some(Placement::Over(between)) => {
                if self.repaired_over.as_ref() == Some(&between) {
                    return false;
                }
                self.repaired_over = Some(between);
                true
            }
            Some(Placement::Apart) => {
                self.repaired_over = None;
                true
            }
            Some(Placement::Directly) | None => {
                self.repaired_over = None;
                false
            }
        }
    }

    /// Forgets what a re-order proved, for a new target or hidden panels.
    pub(super) fn reset(&mut self) {
        self.repaired_over = None;
    }
}

#[cfg(test)]
mod tests {
    use super::{Placement, StackingRepair};

    #[test]
    fn a_window_kept_between_is_accepted_only_after_a_re_order_for_it() {
        let mut repair = StackingRepair::default();
        assert!(!repair.needs_order(Some(Placement::Directly)));
        // A window comes between after the show: it is corrected once.
        assert!(repair.needs_order(Some(Placement::Over(vec![7]))));
        // It is still between after that re-order: the server keeps it there.
        assert!(!repair.needs_order(Some(Placement::Over(vec![7]))));
        assert!(!repair.needs_order(Some(Placement::Over(vec![7]))));
    }

    #[test]
    fn a_changed_window_list_or_a_real_order_change_is_corrected_again() {
        let mut repair = StackingRepair::default();
        assert!(repair.needs_order(Some(Placement::Over(vec![7]))));
        assert!(!repair.needs_order(Some(Placement::Over(vec![7]))));
        // Another window joins the ones between.
        assert!(repair.needs_order(Some(Placement::Over(vec![7, 9]))));
        assert!(!repair.needs_order(Some(Placement::Over(vec![7, 9]))));
        // The target is raised over the panels.
        assert!(repair.needs_order(Some(Placement::Apart)));
        assert!(repair.needs_order(Some(Placement::Over(vec![7, 9]))));
    }

    #[test]
    fn a_new_target_hidden_panels_or_a_missing_target_forget_the_proof() {
        let mut repair = StackingRepair::default();
        assert!(repair.needs_order(Some(Placement::Over(vec![7]))));
        repair.reset();
        assert!(repair.needs_order(Some(Placement::Over(vec![7]))));
        assert!(!repair.needs_order(None));
        assert!(repair.needs_order(Some(Placement::Over(vec![7]))));
        assert!(!repair.needs_order(Some(Placement::Directly)));
        assert!(repair.needs_order(Some(Placement::Over(vec![7]))));
    }
}
