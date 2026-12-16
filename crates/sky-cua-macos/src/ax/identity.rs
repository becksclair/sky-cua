//! Evidence attached to the retained AX object. Never search by these fields.
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::element::{AxElement, AxErr, as_bool, as_string, cf_strings};
use super::target::stale;
use super::tree::{self, Names, WalkStats};
use super::vocab::RawAttrs;
use sky_cua_platform::diagnostics::BackendError;

#[derive(PartialEq)]
pub(super) struct RowMember {
    pub(super) handle: AxElement,
    pub(super) stamp: Stamp,
    pub(super) children: Vec<AxElement>,
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Stamp {
    pub(super) virtualized_parent: bool,
    path: Option<Arc<[(AxElement, Stamp)]>>,
    pub(super) row: Option<Arc<[RowMember]>>,
    role: Option<String>,
    subrole: Option<String>,
    identifier: Option<String>,
    title: Option<String>,
    description: Option<String>,
}

impl Stamp {
    pub(super) fn from_attrs(attrs: &RawAttrs) -> Self {
        Self {
            virtualized_parent: false,
            path: None,
            row: None,
            role: attrs.role.clone(),
            subrole: attrs.subrole.clone(),
            identifier: attrs.identifier.clone(),
            title: attrs.title.clone(),
            description: attrs.description.clone(),
        }
    }

    // AppKit also wraps ordinary NSButtons in AXUnknown. Only propagate
    // evidence of virtualization or ambiguous lineage through descendants.
    pub(super) fn reusable(&self) -> bool {
        !self.virtualized_parent
            && self.subrole.as_deref() != Some("AXCollectionList")
            && !matches!(self.role.as_deref(), None | Some("AXRow" | "AXCell"))
    }

    /// Only the observed window's own AXTitle may follow a verified transition.
    pub(super) fn matches_document(&self, live: &Self, previous: &str, current: &str) -> bool {
        if self.role.as_deref() != Some("AXWindow") || self.title.as_deref() != Some(previous) {
            return false;
        }
        let mut expected = self.clone();
        expected.title = Some(current.to_owned());
        expected == *live
    }

    pub(super) fn is_static_label(&self) -> bool {
        self.role.as_deref() == Some("AXStaticText") && self.subrole.is_none()
    }

    pub(super) fn needs_path(&self) -> bool {
        self.virtualized_parent || self.is_row()
    }

    pub(super) fn supports_effect_value(&self) -> bool {
        matches!(
            self.role.as_deref(),
            Some(
                "AXStaticText" | "AXSlider" | "AXStepper" | "AXIncrementor" | "AXProgressIndicator"
            )
        ) && !super::vocab::is_secure(self.subrole.as_deref())
    }

    pub(super) fn is_row(&self) -> bool {
        self.role.as_deref() == Some("AXRow")
    }

    pub(super) fn row_id(&self) -> Option<&str> {
        self.is_row()
            .then_some(self.identifier.as_deref()?)
            .filter(|s| !s.trim().is_empty())
    }

    // Never use a peer to find the target. An indistinguishable row is
    // negative evidence even when the retained handle still works.
    pub(super) fn conflicts_with(&self, peer: &Self) -> bool {
        peer.is_row()
            && match self.row_id() {
                Some(id) => peer.row_id() == Some(id),
                None => self.title == peer.title && self.description == peer.description,
            }
    }

    pub(super) fn bare(&self) -> Self {
        Self {
            path: None,
            row: None,
            ..self.clone()
        }
    }

    pub(super) fn bind_path(&mut self, path: Vec<(AxElement, Stamp)>) {
        self.path = Some(path.into());
    }

    // Every link must still name exactly one retained child, including
    // the final target when the action selects a row directly.
    fn matches_path(
        &self,
        target: &AxElement,
        deadline: Instant,
        mut read: impl FnMut(&AxElement) -> Option<(Stamp, Vec<AxElement>)>,
    ) -> Option<()> {
        let path = self.path.as_deref()?;
        let mut read = |element: &AxElement| {
            if Instant::now() >= deadline {
                return None;
            }
            let result = read(element)?;
            (Instant::now() < deadline).then_some(result)
        };
        for (i, (handle, expected)) in path.iter().enumerate() {
            let (live, children) = read(handle)?;
            if &live != expected || children.len() > 32 {
                return None;
            }
            let (child, stamp) = path.get(i + 1).map_or((target, self), |(h, s)| (h, s));
            if children.iter().filter(|h| *h == child).count() != 1 {
                return None;
            }
            if stamp.is_row() {
                for peer in children.iter().filter(|h| *h != child) {
                    if stamp.conflicts_with(&read(peer)?.0) {
                        return None;
                    }
                }
            }
        }
        // A direct selection can act on a different record even when
        // the table retained the original row view and identifier.
        if self.is_row() {
            let members = self.row.as_deref()?;
            if &members.first()?.handle != target {
                return None;
            }
            for member in members {
                let (live, children) = read(&member.handle)?;
                if live != member.stamp || children != member.children {
                    return None;
                }
            }
        }
        Some(())
    }

    pub(super) fn labeled_row(&self) -> bool {
        self.is_row()
            && [&self.title, &self.description]
                .iter()
                .any(|s| s.as_ref().is_some_and(|s| !s.trim().is_empty()))
    }

    pub(super) fn verify(&self, element: &AxElement) -> Result<(), BackendError> {
        self.verify_until(element, Instant::now() + Duration::from_millis(150))
    }

    pub(super) fn verify_until(
        &self,
        element: &AxElement,
        deadline: Instant,
    ) -> Result<(), BackendError> {
        if self.needs_path() {
            let names = Names::new();
            let deadline = deadline.min(Instant::now() + Duration::from_millis(150));
            let mut stats = WalkStats::default();
            self.matches_path(element, deadline, |handle| {
                let (attrs, children, capped) =
                    tree::read_element(&names, handle, deadline, &mut stats).ok()?;
                (!capped && !stats.incomplete && !stats.identity_gap)
                    .then(|| (Stamp::from_attrs(&attrs), children))
            })
            .ok_or_else(|| stale("cannot verify a recycled ancestor of the target"))?;
        }
        let values = element
            .copy_multiple(&cf_strings(&[
                "AXRole",
                "AXSubrole",
                "AXIdentifier",
                "AXTitle",
                "AXDescription",
                "AXEnabled",
            ]))
            .map_err(|_| stale("cannot confirm retained element"))?;
        let get = |i: usize| values.get(i).and_then(|v| v.as_deref().ok());
        let current = Self {
            virtualized_parent: self.virtualized_parent,
            path: self.path.clone(),
            row: self.row.clone(),
            role: get(0).and_then(as_string),
            subrole: get(1).and_then(as_string),
            identifier: get(2).and_then(as_string),
            title: get(3).and_then(as_string),
            description: get(4).and_then(as_string),
        };
        let enabled = values
            .get(5)
            .map(|v| v.as_deref().map(as_bool).map_err(|e| *e));
        self.verify_live(&current, enabled)
    }

    /// Read-only live identity verification for targeted detail reads: checks
    /// role, subrole, identifier, title, description, and any recycled-row
    /// ancestry path without requiring the control to be enabled for input.
    pub(super) fn verify_read_only(
        &self,
        element: &AxElement,
        deadline: Instant,
    ) -> Result<usize, BackendError> {
        let mut round_trips = 0usize;
        if self.needs_path() {
            let names = Names::new();
            let deadline = deadline.min(Instant::now() + Duration::from_millis(150));
            let mut stats = WalkStats::default();
            let ok = self.matches_path(element, deadline, |handle| {
                let (attrs, children, capped) =
                    tree::read_element(&names, handle, deadline, &mut stats).ok()?;
                (!capped && !stats.incomplete && !stats.identity_gap)
                    .then(|| (Stamp::from_attrs(&attrs), children))
            });
            round_trips += stats.round_trips;
            ok.ok_or_else(|| stale("cannot verify a recycled ancestor of the target"))?;
        }
        round_trips += 1;
        let values = element
            .copy_multiple(&cf_strings(&[
                "AXRole",
                "AXSubrole",
                "AXIdentifier",
                "AXTitle",
                "AXDescription",
            ]))
            .map_err(|_| stale("cannot confirm retained element"))?;
        let get = |i: usize| values.get(i).and_then(|v| v.as_deref().ok());
        let current = Self {
            virtualized_parent: self.virtualized_parent,
            path: self.path.clone(),
            row: self.row.clone(),
            role: get(0).and_then(as_string),
            subrole: get(1).and_then(as_string),
            identifier: get(2).and_then(as_string),
            title: get(3).and_then(as_string),
            description: get(4).and_then(as_string),
        };
        if self.needs_path() && self.path.is_none() {
            return Err(stale("cannot verify a recycled ancestor of the target"));
        }
        if self.role.is_none() || self != &current {
            return Err(stale("retained element changed"));
        }
        Ok(round_trips)
    }

    fn verify_live(
        &self,
        current: &Self,
        enabled: Option<Result<Option<bool>, AxErr>>,
    ) -> Result<(), BackendError> {
        // The same live button can now act on a different row. Matching the
        // button itself cannot establish continuity of its backing model.
        if self.needs_path() && self.path.is_none() {
            return Err(stale("cannot verify a recycled ancestor of the target"));
        }
        if self.role.is_none() || self != current || !allows_action(enabled) {
            return Err(stale("retained element changed or is no longer enabled"));
        }
        Ok(())
    }
}

fn allows_action(enabled: Option<Result<Option<bool>, AxErr>>) -> bool {
    matches!(
        enabled,
        Some(Ok(Some(true)) | Err(AxErr::ATTRIBUTE_UNSUPPORTED | AxErr::NO_VALUE))
    )
}

#[test]
fn unsupported_enabled_is_distinct_from_disabled_or_failed() {
    assert!(allows_action(Some(Ok(Some(true)))));
    assert!(!allows_action(Some(Ok(Some(false)))));
    assert!(!allows_action(Some(Err(AxErr::CANNOT_COMPLETE))));
    assert!(!allows_action(Some(Ok(None))));
    assert!(!allows_action(None));
    assert!(allows_action(Some(Err(AxErr::ATTRIBUTE_UNSUPPORTED))));
    assert!(allows_action(Some(Err(AxErr::NO_VALUE))));
}

#[test]
fn collection_items_cannot_carry_identity_to_the_next_model() {
    let stamp = Stamp::from_attrs(&RawAttrs {
        role: Some("AXList".into()),
        subrole: Some("AXCollectionList".into()),
        ..Default::default()
    });
    assert!(!stamp.reusable());
}

#[test]
fn identical_descendant_of_a_recycled_row_cannot_authorize_a_write() {
    let mut stamp = Stamp {
        role: Some("AXButton".into()),
        title: Some("Details".into()),
        identifier: Some("details".into()),
        ..Default::default()
    };
    let enabled = Some(Ok(Some(true)));
    assert!(stamp.verify_live(&stamp, enabled).is_ok());
    stamp.virtualized_parent = true;
    let err = stamp.verify_live(&stamp, enabled).unwrap_err();
    assert_eq!(err.code, "SnapshotStale");
    assert!(super::must_surface(&err));
}

#[test]
fn unchanged_identifiable_row_accepts_a_fresh_button() {
    let root = AxElement::application(11);
    let row = AxElement::application(12);
    let child = AxElement::application(13);
    let peer = AxElement::application(14);
    let window = Stamp {
        role: Some("AXWindow".into()),
        ..Default::default()
    };
    let model = Stamp {
        role: Some("AXRow".into()),
        title: Some("Folder A".into()),
        identifier: Some("record".into()),
        ..Default::default()
    };
    let mut stamp = Stamp {
        role: Some("AXButton".into()),
        virtualized_parent: true,
        ..Default::default()
    };
    stamp.bind_path(vec![
        (root.clone(), window.clone()),
        (row.clone(), model.clone()),
    ]);
    assert!(stamp.verify_live(&stamp, Some(Ok(Some(true)))).is_ok());
    assert!(stamp.verify_live(&stamp, Some(Ok(Some(false)))).is_err());
    assert!(
        stamp
            .matches_path(&child, Instant::now(), |_| panic!("expired probe"))
            .is_none()
    );
    for case in [
        "unchanged",
        "new title",
        "absent",
        "duplicate",
        "replaced",
        "partial",
        "detached",
    ] {
        let result =
            stamp.matches_path(&child, Instant::now() + Duration::from_secs(1), |element| {
                if element == &root {
                    return Some((
                        window.clone(),
                        if case == "replaced" {
                            vec![peer.clone()]
                        } else {
                            vec![row.clone(), peer.clone()]
                        },
                    ));
                }
                if element == &peer {
                    return match case {
                        "partial" => None,
                        "duplicate" => Some((model.clone(), vec![])),
                        _ => Some((window.clone(), vec![])),
                    };
                }
                let mut current = model.clone();
                if case == "new title" {
                    current.title = Some("Folder B".into());
                }
                if case == "absent" {
                    current.identifier = None;
                }
                Some((
                    current,
                    if case == "detached" {
                        vec![]
                    } else {
                        vec![child.clone()]
                    },
                ))
            });
        assert_eq!(result.is_some(), case == "unchanged", "{case}");
    }
}

#[test]
fn direct_row_must_remain_unique_and_attached_to_the_original_parent() {
    let root = AxElement::application(20);
    let row = AxElement::application(21);
    let peer = AxElement::application(22);
    let parent = Stamp {
        role: Some("AXTable".into()),
        ..Default::default()
    };
    let model = Stamp {
        role: Some("AXRow".into()),
        identifier: Some("record".into()),
        title: Some("Folder A".into()),
        ..Default::default()
    };
    let enabled = Some(Ok(Some(true)));
    assert!(model.verify_live(&model, enabled).is_err());
    let mut stamp = model.clone();
    stamp.bind_path(vec![(root.clone(), parent.clone())]);
    let child = AxElement::application(23);
    let detail = Stamp {
        role: Some("AXStaticText".into()),
        title: Some("Folder A".into()),
        ..Default::default()
    };
    stamp.row = Some(Arc::from([
        RowMember {
            handle: row.clone(),
            stamp: model.clone(),
            children: vec![child.clone()],
        },
        RowMember {
            handle: child.clone(),
            stamp: detail.clone(),
            children: vec![],
        },
    ]));
    assert!(stamp.verify_live(&stamp, enabled).is_ok());
    assert!(stamp.verify_live(&stamp, Some(Ok(Some(false)))).is_err());
    let mut changed = stamp.clone();
    changed.title = Some("Folder B".into());
    assert!(stamp.verify_live(&changed, enabled).is_err());
    for case in [
        "unchanged",
        "duplicate",
        "replaced",
        "partial",
        "missing child",
        "changed child",
        "incomplete child",
    ] {
        let result = stamp.matches_path(&row, Instant::now() + Duration::from_secs(1), |node| {
            if node == &root {
                return Some((
                    parent.clone(),
                    if case == "replaced" {
                        vec![peer.clone()]
                    } else {
                        vec![row.clone(), peer.clone()]
                    },
                ));
            }
            if node == &row {
                return Some((
                    model.clone(),
                    if case == "missing child" {
                        vec![]
                    } else {
                        vec![child.clone()]
                    },
                ));
            }
            if node == &child {
                let mut live = detail.clone();
                if case == "changed child" {
                    live.title = Some("Folder B".into());
                }
                return (case != "incomplete child").then_some((live, vec![]));
            }
            assert_eq!(node, &peer);
            match case {
                "partial" => None,
                "duplicate" => Some((model.clone(), vec![])),
                _ => Some((
                    Stamp {
                        identifier: Some("other".into()),
                        ..model.clone()
                    },
                    vec![],
                )),
            }
        });
        assert_eq!(result.is_some(), case == "unchanged", "{case}");
    }
}
