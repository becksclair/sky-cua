//! Activation of dormant Chromium and Electron accessibility trees.
//!
//! Chromium-based applications build their web-content accessibility tree
//! only once an assistive technology announces itself. On macOS that signal
//! can be a read of the application's `AXRole`. Brave exposes its toolbar
//! but no web area until that read, even when both attribute writes report
//! failure. Electron also supports `AXManualAccessibility`.
//!
//! `AXEnhancedUserInterface` has side effects in some native applications
//! (window moves animate), so the write is limited to processes whose bundle
//! ships a Chromium engine, and made at most once per process that accepted
//! it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use sky_cua_platform::process::darwin::ProcessGeneration;

use super::WebGap;
use super::element::{AxElement, cf_string};
use super::lane::JobGuard;
use super::tree::WalkOutput;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Engine {
    Electron,
    Chromium,
}

/// `/X.app/Contents/MacOS/X` -> `/X.app/Contents/Frameworks`.
pub(crate) fn frameworks_dir(executable: &Path) -> Option<PathBuf> {
    let contents = executable.parent()?.parent()?;
    (contents.file_name()? == "Contents").then(|| contents.join("Frameworks"))
}

/// Classifies a bundle by the engine framework it ships: Electron ships
/// `Electron Framework.framework`; Chromium browsers ship
/// `<Product> Framework.framework` with a `Helpers` directory of renderer
/// helper apps.
pub(crate) fn engine_from_frameworks(names: &[(String, bool)]) -> Option<Engine> {
    if names
        .iter()
        .any(|(name, _)| name == "Electron Framework.framework")
    {
        return Some(Engine::Electron);
    }
    names
        .iter()
        .any(|(name, has_helpers)| name.ends_with(" Framework.framework") && *has_helpers)
        .then_some(Engine::Chromium)
}

/// The engine of the bundle owning `executable`, cached per path.
pub(crate) fn engine(executable: &str) -> Option<Engine> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Engine>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    if let Some(cached) = cache
        .lock()
        .ok()
        .and_then(|cache| cache.get(executable).copied())
    {
        return cached;
    }
    let detected = frameworks_dir(Path::new(executable)).and_then(|dir| {
        let entries = std::fs::read_dir(&dir).ok()?;
        let names: Vec<(String, bool)> = entries
            .filter_map(Result::ok)
            .map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                let has_helpers = entry.path().join("Helpers").is_dir();
                (name, has_helpers)
            })
            .collect();
        engine_from_frameworks(&names)
    });
    if let Ok(mut cache) = cache.lock() {
        cache.insert(executable.to_string(), detected);
    }
    detected
}

/// A cap can hide a web area, but it does not invalidate an empty one
/// already observed elsewhere in the tree. Never write after a timeout.
pub(super) fn should_activate(first: &WalkOutput) -> bool {
    !first.tree.timed_out
        && (first.stats.empty_web_areas > 0
            || (!first.tree.truncated && first.stats.web_areas == 0))
}

/// What a full walk shows the renderer has not published. Chromium can
/// withhold the page, or only its actions, from a window covered since
/// creation, even after activation. Dialogs and panels can have no page.
pub(super) fn web_gap(walk: &WalkOutput) -> Option<WebGap> {
    let stats = &walk.stats;
    if walk.tree.truncated || walk.tree.timed_out {
        return None;
    }
    if stats.standard_window && stats.web_areas == stats.empty_web_areas {
        return Some(WebGap::Content);
    }
    (stats.web_controls > 0 && stats.web_pressable == 0).then_some(WebGap::Actions)
}

/// Compare emitted elements because reads include pruned wrappers. Only a
/// complete walk with populated web content can justify a smaller tree.
pub(super) fn prefer_reread(first: &WalkOutput, second: &WalkOutput) -> bool {
    let before = first.tree.elements.len();
    let after = second.tree.elements.len();
    if after > before {
        return true;
    }
    if second.tree.timed_out {
        return false;
    }
    if second.tree.truncated {
        // A newly exposed page can fill the same element budget as the toolbar.
        return after == before && second.stats.web_elements > first.stats.web_elements;
    }
    second.stats.web_areas > 0 && second.stats.empty_web_areas == 0
}

/// Processes that accepted an activation write, plus any whose activation is
/// in progress. A process that accepted neither write is released so a later
/// read retries it: an application busy at first contact rejects both.
///
/// Keyed by exact process generation, not pid: a later application that is
/// handed a recorded pid has its own dormant tree and must still be woken.
#[derive(Debug, Default)]
pub(crate) struct ActivationAttempts(HashSet<ProcessGeneration>);

impl ActivationAttempts {
    /// Claims the activation of `process`; false when it already accepted
    /// one or one is in progress.
    pub(crate) fn claim(&mut self, process: ProcessGeneration) -> bool {
        self.0.insert(process)
    }

    /// Records the writes `process` accepted, releasing the claim when it
    /// accepted none.
    pub(crate) fn settle(&mut self, process: &ProcessGeneration, accepted: &[&str]) {
        if accepted.is_empty() {
            self.0.remove(process);
        }
    }
}

/// Announce the reader to the application, then request full accessibility.
/// Only a subsequent observation establishes what the renderer exposed.
pub(crate) fn activate(app: &AxElement, guard: &JobGuard<'_>) -> Vec<&'static str> {
    if !guard.is_abandoned() {
        let _ = app.copy_attribute(&cf_string("AXRole"));
    }
    ["AXManualAccessibility", "AXEnhancedUserInterface"]
        .into_iter()
        .filter(|attribute| {
            !guard.is_abandoned() && app.set_bool(&cf_string(attribute), true).is_ok()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AxTree, tree::WalkStats, vocab};

    fn names(entries: &[(&str, bool)]) -> Vec<(String, bool)> {
        entries
            .iter()
            .map(|(name, helpers)| ((*name).to_string(), *helpers))
            .collect()
    }

    #[test]
    fn frameworks_dir_comes_from_the_bundle_executable() {
        assert_eq!(
            frameworks_dir(Path::new("/Applications/Slack.app/Contents/MacOS/Slack")),
            Some(PathBuf::from("/Applications/Slack.app/Contents/Frameworks"))
        );
        assert_eq!(frameworks_dir(Path::new("/usr/bin/true")), None);
    }

    #[test]
    fn engines_are_recognised_by_their_framework() {
        assert_eq!(
            engine_from_frameworks(&names(&[
                ("Electron Framework.framework", false),
                ("Slack Helper.app", false)
            ])),
            Some(Engine::Electron)
        );
        assert_eq!(
            engine_from_frameworks(&names(&[(
                "Brave Browser Nightly Framework.framework",
                true
            )])),
            Some(Engine::Chromium)
        );
        assert_eq!(
            engine_from_frameworks(&names(&[("Sparkle.framework", false)])),
            None
        );
        assert_eq!(
            engine_from_frameworks(&names(&[("Mantle Framework.framework", false)])),
            None
        );
    }

    fn process(pid: u32, started_at_micros: u64) -> ProcessGeneration {
        ProcessGeneration {
            pid,
            started_at_micros,
        }
    }

    #[test]
    fn a_rejected_activation_is_retried_and_an_accepted_one_is_not() {
        let mut attempts = ActivationAttempts::default();
        let first = process(7, 1_000);
        assert!(attempts.claim(first));
        assert!(
            !attempts.claim(first),
            "an activation in progress is not repeated"
        );
        attempts.settle(&first, &[]);
        assert!(
            attempts.claim(first),
            "a process that accepted nothing is retried"
        );
        attempts.settle(&first, &["AXManualAccessibility"]);
        assert!(
            !attempts.claim(first),
            "an accepted activation is made once"
        );
        assert!(attempts.claim(process(8, 1_000)), "claims are per process");
        assert!(
            attempts.claim(process(7, 2_000)),
            "a later process holding a recycled pid is still activated"
        );
    }

    fn walk(read: usize, web_areas: usize) -> WalkOutput {
        let node =
            vocab::draft(&vocab::RawAttrs::default(), None).into_node(0, None, String::new());
        WalkOutput {
            tree: AxTree {
                elements: vec![node; read],
                truncated: false,
                timed_out: false,
                web_gap: None,
            },
            handles: Vec::new(),
            stamps: Vec::new(),
            attrs: Vec::new(),
            stats: WalkStats {
                read,
                web_areas,
                ..WalkStats::default()
            },
        }
    }

    #[test]
    fn truncation_can_hide_a_web_area_but_does_not_invalidate_an_empty_one() {
        let mut toolbar = walk(58, 0);
        assert!(should_activate(&toolbar));

        toolbar.tree.truncated = true;
        assert!(!should_activate(&toolbar));
        toolbar.stats.web_areas = 1;
        assert!(!should_activate(&toolbar));

        toolbar.stats.empty_web_areas = 1;
        assert!(should_activate(&toolbar));
        toolbar.tree.timed_out = true;
        assert!(!should_activate(&toolbar));
    }

    #[test]
    fn a_full_walk_reports_a_page_that_is_missing() {
        // Brave, covered since creation: 57 toolbar elements, no web area.
        let mut covered = walk(57, 0);
        assert_eq!(web_gap(&covered), None, "a dialog may have no page");
        covered.stats.standard_window = true;
        assert_eq!(web_gap(&covered), Some(WebGap::Content));
        covered.stats.web_areas = 2;
        covered.stats.empty_web_areas = 2;
        assert_eq!(web_gap(&covered), Some(WebGap::Content));
        // An empty frame beside a populated page is ordinary.
        covered.stats.empty_web_areas = 1;
        assert_eq!(web_gap(&covered), None);

        // A stopped walk is already reported as partial.
        covered.stats.empty_web_areas = 2;
        covered.tree.truncated = true;
        assert_eq!(web_gap(&covered), None);
        covered.tree.truncated = false;
        covered.tree.timed_out = true;
        assert_eq!(web_gap(&covered), None);
    }

    #[test]
    fn page_controls_without_any_press_are_reported() {
        // Brave can wake, then keep its button at focus and showmenu only.
        let mut page = walk(61, 1);
        page.stats.standard_window = true;
        assert_eq!(web_gap(&page), None, "a page may have no controls");
        page.stats.web_controls = 2;
        assert_eq!(web_gap(&page), Some(WebGap::Actions));
        page.stats.web_pressable = 1;
        assert_eq!(web_gap(&page), None);
    }

    #[test]
    fn a_smaller_populated_web_tree_must_be_complete_to_replace_the_toolbar() {
        let first = walk(58, 0);
        let mut second = walk(12, 1);
        assert!(!should_activate(&second));
        assert!(prefer_reread(&first, &second));

        second.tree.timed_out = true;
        assert!(!prefer_reread(&first, &second));
        second.tree.timed_out = false;
        second.tree.truncated = true;
        assert!(!prefer_reread(&first, &second));

        // Reading extra unnamed wrappers does not add useful elements.
        second.stats.read = 65;
        assert!(!prefer_reread(&first, &second));

        let mut larger = walk(65, 1);
        larger.tree.truncated = true;
        assert!(prefer_reread(&first, &larger));
    }

    #[test]
    fn web_content_breaks_a_tie_between_capped_walks() {
        let mut first = walk(58, 1);
        first.tree.truncated = true;
        first.stats.empty_web_areas = 1;
        assert!(should_activate(&first));

        let mut second = walk(58, 1);
        second.tree.truncated = true;
        // The cap may stop the walk before it reaches any page controls.
        assert!(!prefer_reread(&first, &second));
        second.stats.web_elements = 1;
        assert!(prefer_reread(&first, &second));

        second.tree.timed_out = true;
        assert!(!prefer_reread(&first, &second));
        second.tree.timed_out = false;
        second.tree.elements.pop();
        assert!(!prefer_reread(&first, &second));
    }
}
