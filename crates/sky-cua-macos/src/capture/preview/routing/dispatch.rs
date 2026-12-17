//! Dispatch refusal gate enforcing fresh full-resolution observation and live
//! target hit testing before any input crosses into execution.

use std::time::Duration;

use sky_cua_macos_core::display_topology::{BoundaryProjection, DisplayIdentity, ProjectionError};
use sky_cua_platform::model::RectF;
use sky_cua_platform::process::darwin::ProcessGeneration;

use super::{SecondaryLocatorThumbnail, ShareId};

/// Distinguishes full-resolution observations from read-only preview streams
/// and locator thumbnails. Only `FullResolutionObservation` may ever be
/// validated for dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    FullResolutionObservation,
    PreviewStreamUpdate,
    SecondaryLocatorThumbnail,
}

/// Typed observation handle presented to the dispatch gate.
#[derive(Debug, Clone)]
pub struct ObservationTicket {
    pub view_kind: ViewKind,
    pub share_id: ShareId,
    pub generation: u64,
    pub consent_generation: u64,
    pub observed_at: Duration,
    pub max_age: Duration,
    pub expires_at: Option<Duration>,
    pub display_id: u32,
    pub display_identity: DisplayIdentity,
    pub target_owner: Option<ProcessGeneration>,
    pub target_window_id: Option<u32>,
    pub logical_rect: RectF,
    pub whole_px: (u32, u32),
    pub is_small_image: bool,
    pub boundary: Option<BoundaryProjection>,
}

impl ObservationTicket {
    /// Builds a ticket representing a secondary locator thumbnail so callers
    /// attempting to dispatch from it are deterministically refused.
    #[must_use]
    pub fn from_secondary_thumbnail(
        thumbnail: &SecondaryLocatorThumbnail,
        consent_generation: u64,
    ) -> Self {
        Self {
            view_kind: ViewKind::SecondaryLocatorThumbnail,
            share_id: thumbnail.share_id,
            generation: thumbnail.generation,
            consent_generation,
            observed_at: thumbnail.presented,
            max_age: thumbnail.expires_at.saturating_sub(thumbnail.issued_at),
            expires_at: Some(thumbnail.expires_at),
            display_id: thumbnail.display_id,
            display_identity: thumbnail.display_identity.clone(),
            target_owner: None,
            target_window_id: None,
            logical_rect: thumbnail.logical_rect.clone(),
            whole_px: thumbnail.region.whole,
            is_small_image: true,
            boundary: None,
        }
    }
}

/// Live window-server + Accessibility hit-test outcome at a projected desktop
/// point immediately before input dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HitTestResult {
    /// Confirmed exact target window and process on the expected display.
    MatchedWindow {
        display_id: u32,
        owner: ProcessGeneration,
        window_id: u32,
    },
    /// Confirmed unobstructed display surface for an authorized display share.
    MatchedDisplay { display_id: u32 },
    /// A covering window from another app or surface sits over the point.
    OccludedByCover {
        cover_window_id: u32,
        display_id: u32,
    },
    /// A sibling window (same or different app) would receive the click.
    WrongTargetWindow { hit_window_id: u32, display_id: u32 },
    /// A modal sheet or attached dialog is blocking the target window.
    BlockedBySheet {
        sheet_window_id: u32,
        display_id: u32,
    },
    /// Point landed on an unshared or unexpected display.
    UnsharedDisplay { display_id: u32 },
    /// Target no longer exists at this coordinate.
    #[default]
    NoTarget,
}

/// Independent live target hit tester required before any input dispatch.
pub trait TargetHitTester {
    fn hit_test(&self, desktop_point: (f64, f64)) -> HitTestResult;
}

/// Explicit refusal reasons returned by [`super::PreviewRouter::validate_dispatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DispatchRefusal {
    SessionLocked,
    RevalidationRequired,
    ConsentChanged,
    ExpiredSecondaryThumbnail,
    SecondaryThumbnailRequiresFreshObservation,
    PreviewNotDispatchable,
    SmallImageNotDispatchable,
    ShareUnauthorizedOrRevoked,
    UnsharedDisplay(u32),
    StaleGeneration { ticket: u64, current: u64 },
    ObservationExpired,
    OutOfBoundsOrClipped(ProjectionError),
    BlockedBySheet { sheet_window_id: u32 },
    OccludedByCover { cover_window_id: u32 },
    WrongTargetWindow { hit_window_id: u32 },
    TargetMismatch,
}

/// Proven, freshly validated dispatch coordinates produced only after
/// generation, authority, geometry, and live hit-test verification succeed.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedDispatch {
    pub share_id: ShareId,
    pub generation: u64,
    pub display_id: u32,
    pub desktop_point: (f64, f64),
    pub target_window_id: Option<u32>,
}
