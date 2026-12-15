//! Evidence attached to the retained AX object. Never search by these fields.
use super::element::{AxElement, AxErr, as_bool, as_string, cf_strings};
use super::target::stale;
use super::vocab::RawAttrs;
use sky_cua_platform::diagnostics::BackendError;

#[derive(Clone, Default, PartialEq)]
pub(super) struct Stamp {
    pub(super) virtualized_parent: bool,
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

    pub(super) fn verify(&self, element: &AxElement) -> Result<(), BackendError> {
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
            virtualized_parent: false,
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

    fn verify_live(
        &self,
        current: &Self,
        enabled: Option<Result<Option<bool>, AxErr>>,
    ) -> Result<(), BackendError> {
        // The same live button can now act on a different row. Matching the
        // button itself cannot establish continuity of its backing model.
        if self.virtualized_parent {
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
