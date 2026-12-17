//! Pure macOS display identity, topology tracking, and boundary reconciliation.
//!
//! This module stays free of Apple framework calls so every workspace target
//! builds and tests its identity matching, negative-origin geometry, rotation
//! tracking, Space transitions, and partial-window boundary crops.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};
use sky_cua_platform::model::{CoordinateSpace, DisplayInfo, PixelSize, RectF};

use crate::coords::desktop_rect;
use crate::types::WINDOW_BACKEND;

/// Stable hardware and live-attachment identifiers for one macOS display.
///
/// Reattached devices must never be matched by list index, resolution, or
/// display name alone. Only a matching persistent UUID, the unique built-in
/// panel, or a non-zero `(vendor, model, serial)` tuple establishes the same
/// physical display across reconnects.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DisplayIdentity {
    pub cg_display_id: u32,
    pub uuid: Option<String>,
    pub vendor: u32,
    pub model: u32,
    pub serial: u32,
    pub unit: u32,
    pub builtin: bool,
}

/// Result of comparing two display descriptors for physical device identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceMatch {
    /// Confirmed to be the same physical monitor.
    SameDevice,
    /// Confirmed to be a different physical monitor.
    Different,
    /// Neither UUID nor a hardware serial can verify identity; never treat as
    /// the same reattached device automatically.
    Unverifiable,
}

impl DisplayIdentity {
    fn normalized_uuid(&self) -> Option<&str> {
        self.uuid
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    /// True when this display has enough hardware identity to recognize it
    /// across a disconnect/reconnect that changes its `CGDirectDisplayID`.
    #[must_use]
    pub fn has_stable_identity(&self) -> bool {
        self.builtin
            || self.normalized_uuid().is_some()
            || (self.vendor != 0 && self.model != 0 && self.serial != 0)
    }

    /// Compares physical hardware identity, ignoring list index, resolution,
    /// display name, and transient `CGDirectDisplayID`.
    #[must_use]
    pub fn same_physical_device(&self, other: &Self) -> DeviceMatch {
        if self.builtin != other.builtin {
            return DeviceMatch::Different;
        }
        let self_uuid = self.normalized_uuid();
        let other_uuid = other.normalized_uuid();
        if let (Some(a), Some(b)) = (self_uuid, other_uuid) {
            if !a.eq_ignore_ascii_case(b) {
                return DeviceMatch::Different;
            }
            if hardware_triple_contradicts(self, other) {
                return DeviceMatch::Different;
            }
            return DeviceMatch::SameDevice;
        }
        if self.builtin {
            if self.vendor != 0
                && other.vendor != 0
                && (self.vendor != other.vendor
                    || (self.model != 0 && other.model != 0 && self.model != other.model))
            {
                return DeviceMatch::Different;
            }
            return DeviceMatch::SameDevice;
        }
        if self.vendor != 0
            && self.model != 0
            && self.serial != 0
            && other.vendor != 0
            && other.model != 0
            && other.serial != 0
        {
            return if (self.vendor, self.model, self.serial)
                == (other.vendor, other.model, other.serial)
            {
                DeviceMatch::SameDevice
            } else {
                DeviceMatch::Different
            };
        }
        if (self.vendor != 0 && other.vendor != 0 && self.vendor != other.vendor)
            || (self.model != 0 && other.model != 0 && self.model != other.model)
            || (self.serial != 0 && other.serial != 0 && self.serial != other.serial)
        {
            return DeviceMatch::Different;
        }
        DeviceMatch::Unverifiable
    }

    /// True when both descriptors refer to the same active attachment without a
    /// reconnect ID change.
    #[must_use]
    pub fn same_live_attachment(&self, other: &Self) -> bool {
        self.cg_display_id == other.cg_display_id
            && self.same_physical_device(other) == DeviceMatch::SameDevice
    }
}

fn hardware_triple_contradicts(a: &DisplayIdentity, b: &DisplayIdentity) -> bool {
    a.vendor != 0
        && b.vendor != 0
        && a.model != 0
        && b.model != 0
        && a.serial != 0
        && b.serial != 0
        && (a.vendor, a.model, a.serial) != (b.vendor, b.model, b.serial)
}

/// Normalizes a CoreGraphics rotation angle in degrees into `[0, 360)`.
#[must_use]
pub fn canonical_rotation(degrees: f64) -> f64 {
    if !degrees.is_finite() {
        return 0.0;
    }
    let normalized = degrees.rem_euclid(360.0);
    for quarter in [0.0, 90.0, 180.0, 270.0] {
        if (normalized - quarter).abs() < 0.01 {
            return quarter;
        }
    }
    if (normalized - 360.0).abs() < 0.01 {
        0.0
    } else {
        normalized
    }
}

/// Full display state tracked across mode, backing scale, rotation, origin,
/// mirroring, sleep, and connection transitions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayDescriptor {
    pub identity: DisplayIdentity,
    /// Enumeration position only; never used to identify a reattached display.
    pub index: u32,
    /// Human-readable label only; never used to identify a reattached display.
    pub name: Option<String>,
    pub primary: bool,
    /// Global desktop points with top-left origin. External displays placed
    /// left of or above the primary have negative `x` or `y` origins.
    pub logical_rect: RectF,
    pub pixel_size: PixelSize,
    pub backing_scale: f64,
    pub rotation_degrees: f64,
    pub mode_id: i32,
    pub refresh_hz: f64,
    pub online: bool,
    pub active: bool,
    pub asleep: bool,
    pub mirrored_of: Option<u32>,
}

impl DisplayDescriptor {
    /// True when this display has finite, positive geometry and is awake and
    /// active.
    #[must_use]
    pub fn is_usable(&self) -> bool {
        self.online
            && self.active
            && !self.asleep
            && rect_is_finite_positive(&self.logical_rect)
            && self.pixel_size.width > 0
            && self.pixel_size.height > 0
            && self.backing_scale.is_finite()
            && self.backing_scale > 0.0
    }

    #[must_use]
    pub fn contains_desktop_point(&self, (x, y): (f64, f64)) -> bool {
        x >= self.logical_rect.x
            && x < self.logical_rect.right()
            && y >= self.logical_rect.y
            && y < self.logical_rect.bottom()
    }

    /// Converts a display-local logical point (`>= 0`) into global desktop
    /// points, preserving negative display origins.
    #[must_use]
    pub fn local_to_desktop(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (self.logical_rect.x + x, self.logical_rect.y + y)
    }

    /// Converts a global desktop point into display-local logical coordinates.
    #[must_use]
    pub fn desktop_to_local(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (x - self.logical_rect.x, y - self.logical_rect.y)
    }

    /// Converts a pixel coordinate inside a display capture of size `whole_px`
    /// into global desktop points, honoring negative display origins and
    /// half-open `[0, width) × [0, height)` pixel bounds.
    pub fn capture_pixel_to_desktop(
        &self,
        (px, py): (f64, f64),
        whole_px: (u32, u32),
    ) -> Result<(f64, f64), ProjectionError> {
        if !self.is_usable() || whole_px.0 == 0 || whole_px.1 == 0 {
            return Err(ProjectionError::InvalidGeometry);
        }
        if !px.is_finite()
            || !py.is_finite()
            || px < 0.0
            || py < 0.0
            || px >= f64::from(whole_px.0)
            || py >= f64::from(whole_px.1)
        {
            return Err(ProjectionError::PointOutOfBounds);
        }
        let local_x = px * self.logical_rect.width / f64::from(whole_px.0);
        let local_y = py * self.logical_rect.height / f64::from(whole_px.1);
        Ok(self.local_to_desktop((local_x, local_y)))
    }

    #[must_use]
    pub fn to_display_info(&self) -> DisplayInfo {
        DisplayInfo {
            display_id: self.identity.cg_display_id.to_string(),
            name: self.name.clone(),
            index: self.index,
            primary: self.primary,
            logical_rect: self.logical_rect.clone(),
            pixel_size: Some(self.pixel_size.clone()),
            scale_factor: Some(self.backing_scale),
            backend: WINDOW_BACKEND.to_string(),
        }
    }

    fn mode_or_scale_differs(&self, other: &Self) -> bool {
        self.mode_id != other.mode_id
            || self.pixel_size != other.pixel_size
            || (self.backing_scale - other.backing_scale).abs() > 1e-6
            || (self.logical_rect.width - other.logical_rect.width).abs() > 1e-6
            || (self.logical_rect.height - other.logical_rect.height).abs() > 1e-6
            || (self.refresh_hz - other.refresh_hz).abs() > 1e-3
    }

    fn origin_differs(&self, other: &Self) -> bool {
        (self.logical_rect.x - other.logical_rect.x).abs() > 1e-6
            || (self.logical_rect.y - other.logical_rect.y).abs() > 1e-6
    }

    fn rotation_differs(&self, other: &Self) -> bool {
        (canonical_rotation(self.rotation_degrees) - canonical_rotation(other.rotation_degrees))
            .abs()
            > 1e-3
    }
}

/// Tracked macOS Spaces state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SpaceState {
    /// Incremented on every observed `NSWorkspaceActiveSpaceDidChangeNotification`
    /// or Space switch.
    pub space_generation: u64,
    /// Mirrors `NSScreen.screensHaveSeparateSpaces`.
    pub separate_spaces: bool,
    /// Optional per-display active Space IDs (populated by synthetic fixtures
    /// or platform probes when known).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub active_space_by_display: BTreeMap<u32, u64>,
}

/// Kind of window attached to an authorized document window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachedSurfaceKind {
    Sheet,
    Popover,
    ModalDialog,
}

/// A sheet, popover, or modal surface attached to a tracked window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AttachedSurface {
    pub window_id: u32,
    pub frame: RectF,
    pub kind: AttachedSurfaceKind,
}

/// Live window state reconciled against the active display topology.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackedWindowState {
    pub owner_pid: u32,
    pub owner_started_at_micros: u64,
    pub window_id: u32,
    pub frame: RectF,
    pub on_screen: bool,
    /// Optional Space membership ID when known.
    pub space_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attached_surfaces: Vec<AttachedSurface>,
    /// On separate Spaces, a window straddling two displays is only visibly
    /// scanned out on one display; this records the visible display ID from
    /// #41 placement/hit-testing when known.
    pub visible_display_hint: Option<u32>,
}

/// Typed cause for publishing a new mapping generation and invalidating old
/// observations, frames, crops, and action coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvalidationReason {
    DisplayAdded,
    DisplayRemoved,
    DisplayReconnected,
    DisplayReplacedOrUnverifiable,
    PrimaryDisplayChanged,
    DisplayModeOrScaleChanged,
    DisplayOriginChanged,
    DisplayRotationChanged,
    DisplayAvailabilityChanged,
    ActiveSpaceChanged,
    WindowFrameChanged,
    WindowMovedAcrossDisplay,
    WindowSpanChanged,
    WindowLostOrClosed,
    AttachedSurfaceChanged,
    AppLifetimeChanged,
    SessionLocked,
    SessionUnlockedNeedsRevalidation,
    ConsentChanged,
    ShareRevoked,
    ActiveTargetChanged,
    StreamStopped,
}

/// Deterministic summary of a `TopologySnapshot` carried on generation events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TopologyFingerprint {
    pub display_count: usize,
    pub primary_display_id: Option<u32>,
    pub space_generation: u64,
    pub consent_generation: u64,
    pub session_locked: bool,
    pub hash: u64,
}

/// Complete re-enumerated topology, Space, lock, and consent state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopologySnapshot {
    pub displays: Vec<DisplayDescriptor>,
    pub space: SpaceState,
    pub session_locked: bool,
    pub consent_generation: u64,
}

impl TopologySnapshot {
    /// Displays sorted canonically by `cg_display_id`.
    #[must_use]
    pub fn sorted_displays(&self) -> Vec<&DisplayDescriptor> {
        let mut displays: Vec<_> = self.displays.iter().collect();
        displays.sort_by_key(|display| display.identity.cg_display_id);
        displays
    }

    #[must_use]
    pub fn primary_display(&self) -> Option<&DisplayDescriptor> {
        self.displays
            .iter()
            .find(|display| display.primary)
            .or_else(|| self.displays.first())
    }

    #[must_use]
    pub fn find_by_cg_id(&self, cg_display_id: u32) -> Option<&DisplayDescriptor> {
        self.displays
            .iter()
            .find(|display| display.identity.cg_display_id == cg_display_id)
    }

    /// Finds the unique display matching `identity` by physical device
    /// identity. Returns `None` if missing, different, unverifiable, or
    /// ambiguous.
    #[must_use]
    pub fn find_physical_device(&self, identity: &DisplayIdentity) -> Option<&DisplayDescriptor> {
        let mut matches = self.displays.iter().filter(|display| {
            display.identity.same_physical_device(identity) == DeviceMatch::SameDevice
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    /// Deterministic fingerprint of all mapping-relevant topology state.
    #[must_use]
    pub fn fingerprint(&self) -> TopologyFingerprint {
        let mut hasher = Fnv1a::default();
        self.session_locked.hash(&mut hasher);
        self.consent_generation.hash(&mut hasher);
        self.space.space_generation.hash(&mut hasher);
        self.space.separate_spaces.hash(&mut hasher);
        for (display_id, space_id) in &self.space.active_space_by_display {
            display_id.hash(&mut hasher);
            space_id.hash(&mut hasher);
        }
        for display in self.sorted_displays() {
            display.identity.hash(&mut hasher);
            display.primary.hash(&mut hasher);
            display.logical_rect.x.to_bits().hash(&mut hasher);
            display.logical_rect.y.to_bits().hash(&mut hasher);
            display.logical_rect.width.to_bits().hash(&mut hasher);
            display.logical_rect.height.to_bits().hash(&mut hasher);
            display.pixel_size.width.hash(&mut hasher);
            display.pixel_size.height.hash(&mut hasher);
            display.backing_scale.to_bits().hash(&mut hasher);
            canonical_rotation(display.rotation_degrees)
                .to_bits()
                .hash(&mut hasher);
            display.mode_id.hash(&mut hasher);
            display.online.hash(&mut hasher);
            display.active.hash(&mut hasher);
            display.asleep.hash(&mut hasher);
            display.mirrored_of.hash(&mut hasher);
        }
        TopologyFingerprint {
            display_count: self.displays.len(),
            primary_display_id: self.primary_display().map(|d| d.identity.cg_display_id),
            space_generation: self.space.space_generation,
            consent_generation: self.consent_generation,
            session_locked: self.session_locked,
            hash: hasher.finish(),
        }
    }

    /// Computes every invalidation reason between `self` and a newly
    /// re-enumerated `next` snapshot.
    #[must_use]
    pub fn diff(&self, next: &Self) -> Vec<InvalidationReason> {
        let mut reasons = Vec::new();
        let push = |reasons: &mut Vec<InvalidationReason>, reason: InvalidationReason| {
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        };

        if !self.session_locked && next.session_locked {
            push(&mut reasons, InvalidationReason::SessionLocked);
        } else if self.session_locked && !next.session_locked {
            push(
                &mut reasons,
                InvalidationReason::SessionUnlockedNeedsRevalidation,
            );
        }
        if self.consent_generation != next.consent_generation {
            push(&mut reasons, InvalidationReason::ConsentChanged);
        }
        if self.space != next.space {
            push(&mut reasons, InvalidationReason::ActiveSpaceChanged);
        }

        let prev_primary = self.primary_display().map(|d| &d.identity);
        let next_primary = next.primary_display().map(|d| &d.identity);
        if let (Some(a), Some(b)) = (prev_primary, next_primary)
            && !a.same_live_attachment(b)
        {
            push(&mut reasons, InvalidationReason::PrimaryDisplayChanged);
        } else if prev_primary.is_some() != next_primary.is_some() {
            push(&mut reasons, InvalidationReason::PrimaryDisplayChanged);
        }

        let prev_by_id: HashMap<u32, &DisplayDescriptor> = self
            .displays
            .iter()
            .map(|d| (d.identity.cg_display_id, d))
            .collect();
        let next_by_id: HashMap<u32, &DisplayDescriptor> = next
            .displays
            .iter()
            .map(|d| (d.identity.cg_display_id, d))
            .collect();

        let mut matched_next_ids = Vec::new();
        for prev in &self.displays {
            if let Some(curr) = next_by_id.get(&prev.identity.cg_display_id) {
                matched_next_ids.push(curr.identity.cg_display_id);
                match prev.identity.same_physical_device(&curr.identity) {
                    DeviceMatch::SameDevice => {
                        record_display_property_changes(prev, curr, &mut reasons);
                    }
                    DeviceMatch::Different | DeviceMatch::Unverifiable => {
                        push(
                            &mut reasons,
                            InvalidationReason::DisplayReplacedOrUnverifiable,
                        );
                    }
                }
            } else if let Some(reattached) = next.find_physical_device(&prev.identity) {
                matched_next_ids.push(reattached.identity.cg_display_id);
                push(&mut reasons, InvalidationReason::DisplayReconnected);
                record_display_property_changes(prev, reattached, &mut reasons);
            } else {
                push(&mut reasons, InvalidationReason::DisplayRemoved);
            }
        }

        for curr in &next.displays {
            if !prev_by_id.contains_key(&curr.identity.cg_display_id)
                && !matched_next_ids.contains(&curr.identity.cg_display_id)
            {
                push(&mut reasons, InvalidationReason::DisplayAdded);
            }
        }

        reasons.sort();
        reasons
    }
}

fn record_display_property_changes(
    prev: &DisplayDescriptor,
    curr: &DisplayDescriptor,
    reasons: &mut Vec<InvalidationReason>,
) {
    let mut push = |reason: InvalidationReason| {
        if !reasons.contains(&reason) {
            reasons.push(reason);
        }
    };
    if prev.primary != curr.primary {
        push(InvalidationReason::PrimaryDisplayChanged);
    }
    if prev.mode_or_scale_differs(curr) {
        push(InvalidationReason::DisplayModeOrScaleChanged);
    }
    if prev.origin_differs(curr) {
        push(InvalidationReason::DisplayOriginChanged);
    }
    if prev.rotation_differs(curr) {
        push(InvalidationReason::DisplayRotationChanged);
    }
    if prev.online != curr.online
        || prev.active != curr.active
        || prev.asleep != curr.asleep
        || prev.mirrored_of != curr.mirrored_of
    {
        push(InvalidationReason::DisplayAvailabilityChanged);
    }
}

/// Non-empty integer pixel crop inside a captured frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PixelCrop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelCrop {
    #[must_use]
    pub fn right(&self) -> u32 {
        self.x + self.width
    }

    #[must_use]
    pub fn bottom(&self) -> u32 {
        self.y + self.height
    }
}

/// One side of a window's intersection with an active display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayWindowSlice {
    pub display_id: u32,
    pub display_identity: DisplayIdentity,
    /// Global desktop coordinates of the overlapping portion (negative origins
    /// preserved).
    pub logical_intersection: RectF,
    /// Coordinates relative to this display's top-left corner (`>= 0`).
    pub display_local_rect: RectF,
    /// Coordinates relative to the window's top-left corner (`>= 0`).
    pub window_local_rect: RectF,
    /// Exact pixel rectangle inside the window's captured buffer corresponding
    /// to this display's portion.
    pub source_pixel_crop: PixelCrop,
    pub display_backing_scale: f64,
    pub display_rotation_degrees: f64,
    pub area_fraction: f64,
    /// False when `separate_spaces` is enabled and macOS clips this slice out
    /// of scanout because another display owns the visible window.
    pub visible_on_display: bool,
}

/// Reconciled projection for one window across one or more displays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoundaryProjection {
    pub window_frame: RectF,
    pub capture_scale: f64,
    pub capture_pixel_size: (u32, u32),
    pub separate_spaces: bool,
    pub straddles_boundary: bool,
    pub primary_slice_display_id: u32,
    pub slices: Vec<DisplayWindowSlice>,
}

/// A projected coordinate with display provenance and scanout visibility.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectedPoint {
    pub desktop: (f64, f64),
    pub display_id: u32,
    pub display_local: (f64, f64),
    pub display_backing_scale: f64,
    pub visible_on_display: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionError {
    InvalidGeometry,
    NoIntersectingDisplay,
    PointOutOfBounds,
    ClippedBySeparateSpaces { display_id: u32 },
}

/// Selects the dominant display for `window_frame` using the same rule as
/// [`reconcile_window_boundary`]: honors `visible_display_hint` under separate
/// Spaces when it intersects the window, otherwise largest overlap area, then
/// higher backing scale, then primary flag, then leftmost origin, then
/// `cg_display_id`.
#[must_use]
pub fn dominant_display_for_window<'a>(
    window_frame: &RectF,
    displays: &'a [DisplayDescriptor],
    separate_spaces: bool,
    visible_display_hint: Option<u32>,
) -> Option<&'a DisplayDescriptor> {
    if !rect_is_finite_positive(window_frame) {
        return None;
    }
    let mut candidates: Vec<(&DisplayDescriptor, f64)> = displays
        .iter()
        .filter(|display| display.is_usable())
        .filter_map(|display| {
            let overlap = rect_intersection(window_frame, &display.logical_rect)?;
            Some((display, overlap.width * overlap.height))
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }
    if separate_spaces
        && let Some(hint) = visible_display_hint
        && let Some((display, _)) = candidates
            .iter()
            .find(|(display, _)| display.identity.cg_display_id == hint)
    {
        return Some(*display);
    }
    candidates.sort_by(|(da, area_a), (db, area_b)| {
        area_b
            .total_cmp(area_a)
            .then_with(|| db.backing_scale.total_cmp(&da.backing_scale))
            .then_with(|| db.primary.cmp(&da.primary))
            .then_with(|| da.logical_rect.x.total_cmp(&db.logical_rect.x))
            .then_with(|| da.identity.cg_display_id.cmp(&db.identity.cg_display_id))
    });
    Some(candidates[0].0)
}

/// Reconciles a window's global logical frame against active displays,
/// producing exact partial-window crops on every side of any display boundary
/// while preserving negative origins and separate-Spaces visibility rules.
pub fn reconcile_window_boundary(
    window_frame: &RectF,
    displays: &[DisplayDescriptor],
    capture_scale: f64,
    capture_pixel_size: (u32, u32),
    separate_spaces: bool,
    visible_display_hint: Option<u32>,
) -> Result<BoundaryProjection, ProjectionError> {
    if !(rect_is_finite_positive(window_frame)
        && capture_scale.is_finite()
        && capture_scale > 0.0
        && capture_pixel_size.0 > 0
        && capture_pixel_size.1 > 0)
    {
        return Err(ProjectionError::InvalidGeometry);
    }

    let window_area = window_frame.width * window_frame.height;
    let mut raw_slices: Vec<(DisplayWindowSlice, bool)> = Vec::new();
    for display in displays {
        if !display.is_usable() {
            continue;
        }
        let Some(overlap) = rect_intersection(window_frame, &display.logical_rect) else {
            continue;
        };
        let display_local_rect = desktop_rect(
            overlap.x - display.logical_rect.x,
            overlap.y - display.logical_rect.y,
            overlap.width,
            overlap.height,
        );
        let window_local_rect = desktop_rect(
            overlap.x - window_frame.x,
            overlap.y - window_frame.y,
            overlap.width,
            overlap.height,
        );
        let source_pixel_crop = window_local_to_crop(
            &window_local_rect,
            (window_frame.width, window_frame.height),
            capture_pixel_size,
        );
        let area_fraction = (overlap.width * overlap.height / window_area).clamp(0.0, 1.0);
        raw_slices.push((
            DisplayWindowSlice {
                display_id: display.identity.cg_display_id,
                display_identity: display.identity.clone(),
                logical_intersection: overlap,
                display_local_rect,
                window_local_rect,
                source_pixel_crop,
                display_backing_scale: display.backing_scale,
                display_rotation_degrees: canonical_rotation(display.rotation_degrees),
                area_fraction,
                visible_on_display: true,
            },
            display.primary,
        ));
    }

    if raw_slices.is_empty() {
        return Err(ProjectionError::NoIntersectingDisplay);
    }

    // Order slices identically to `dominant_display_for_window`: largest area,
    // higher backing scale, primary display, left-to-right origin, display ID.
    raw_slices.sort_by(|(a, a_primary), (b, b_primary)| {
        b.area_fraction
            .total_cmp(&a.area_fraction)
            .then_with(|| b.display_backing_scale.total_cmp(&a.display_backing_scale))
            .then_with(|| b_primary.cmp(a_primary))
            .then_with(|| {
                a.logical_intersection
                    .x
                    .total_cmp(&b.logical_intersection.x)
            })
            .then_with(|| a.display_id.cmp(&b.display_id))
    });
    let mut raw_slices: Vec<DisplayWindowSlice> =
        raw_slices.into_iter().map(|(slice, _)| slice).collect();

    let straddles_boundary = raw_slices.len() > 1;
    let primary_slice_display_id = if separate_spaces
        && let Some(hint) = visible_display_hint
        && raw_slices.iter().any(|slice| slice.display_id == hint)
    {
        hint
    } else {
        raw_slices[0].display_id
    };

    if separate_spaces && straddles_boundary {
        for slice in &mut raw_slices {
            slice.visible_on_display = slice.display_id == primary_slice_display_id;
        }
    }

    Ok(BoundaryProjection {
        window_frame: window_frame.clone(),
        capture_scale,
        capture_pixel_size,
        separate_spaces,
        straddles_boundary,
        primary_slice_display_id,
        slices: raw_slices,
    })
}

impl BoundaryProjection {
    /// Projects a pixel coordinate from the captured window buffer (scaled to
    /// `whole_px`) into global desktop space, identifying the containing
    /// display slice and enforcing separate-Spaces visibility.
    pub fn project_source_pixel(
        &self,
        (px, py): (f64, f64),
        whole_px: (u32, u32),
    ) -> Result<ProjectedPoint, ProjectionError> {
        if whole_px.0 == 0
            || whole_px.1 == 0
            || !px.is_finite()
            || !py.is_finite()
            || px < 0.0
            || py < 0.0
            || px >= f64::from(whole_px.0)
            || py >= f64::from(whole_px.1)
        {
            return Err(ProjectionError::PointOutOfBounds);
        }
        let desktop_x = self.window_frame.x + px * self.window_frame.width / f64::from(whole_px.0);
        let desktop_y = self.window_frame.y + py * self.window_frame.height / f64::from(whole_px.1);
        self.locate_desktop_point((desktop_x, desktop_y))
    }

    /// Locates a global desktop point within one reconciled display slice.
    pub fn locate_desktop_point(
        &self,
        (x, y): (f64, f64),
    ) -> Result<ProjectedPoint, ProjectionError> {
        let slice = self
            .slices
            .iter()
            .find(|slice| rect_contains_half_open(&slice.logical_intersection, (x, y)))
            .ok_or(ProjectionError::PointOutOfBounds)?;
        if !slice.visible_on_display {
            return Err(ProjectionError::ClippedBySeparateSpaces {
                display_id: slice.display_id,
            });
        }
        let display_origin_x = slice.logical_intersection.x - slice.display_local_rect.x;
        let display_origin_y = slice.logical_intersection.y - slice.display_local_rect.y;
        Ok(ProjectedPoint {
            desktop: (x, y),
            display_id: slice.display_id,
            display_local: (x - display_origin_x, y - display_origin_y),
            display_backing_scale: slice.display_backing_scale,
            visible_on_display: slice.visible_on_display,
        })
    }

    /// Converts a global desktop point back into source capture pixels.
    pub fn desktop_to_source_pixel(
        &self,
        (x, y): (f64, f64),
    ) -> Result<(f64, f64), ProjectionError> {
        let _ = self.locate_desktop_point((x, y))?;
        let px = (x - self.window_frame.x) * f64::from(self.capture_pixel_size.0)
            / self.window_frame.width;
        let py = (y - self.window_frame.y) * f64::from(self.capture_pixel_size.1)
            / self.window_frame.height;
        Ok((px, py))
    }

    /// Display IDs touched by this window, sorted deterministically.
    #[must_use]
    pub fn display_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.slices.iter().map(|s| s.display_id).collect();
        ids.sort_unstable();
        ids
    }
}

fn rect_is_finite_positive(rect: &RectF) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

/// Intersection of two desktop-logical rectangles, or `None` when disjoint.
#[must_use]
pub fn rect_intersection(a: &RectF, b: &RectF) -> Option<RectF> {
    if !rect_is_finite_positive(a) || !rect_is_finite_positive(b) {
        return None;
    }
    let x1 = a.x.max(b.x);
    let y1 = a.y.max(b.y);
    let x2 = a.right().min(b.right());
    let y2 = a.bottom().min(b.bottom());
    let width = x2 - x1;
    let height = y2 - y1;
    (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0).then_some(RectF {
        x: x1,
        y: y1,
        width,
        height,
        space: CoordinateSpace::DesktopLogical,
    })
}

fn rect_contains_half_open(rect: &RectF, (x, y): (f64, f64)) -> bool {
    x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom()
}

fn window_local_to_crop(
    local: &RectF,
    window_size: (f64, f64),
    capture_size: (u32, u32),
) -> PixelCrop {
    let map_axis = |origin: f64, len: f64, total_pt: f64, total_px: u32| -> (u32, u32) {
        let start = ((origin / total_pt) * f64::from(total_px)).floor().max(0.0) as u32;
        let end = (((origin + len) / total_pt) * f64::from(total_px))
            .ceil()
            .min(f64::from(total_px)) as u32;
        let start = start.min(total_px.saturating_sub(1));
        let width = end.saturating_sub(start).max(1).min(total_px - start);
        (start, width)
    };
    let (x, width) = map_axis(local.x, local.width, window_size.0, capture_size.0);
    let (y, height) = map_axis(local.y, local.height, window_size.1, capture_size.1);
    PixelCrop {
        x,
        y,
        width,
        height,
    }
}

/// Deterministic 64-bit FNV-1a hasher for topology fingerprints.
struct Fnv1a(u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for Fnv1a {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 ^= u64::from(byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn builtin_2x_primary() -> DisplayDescriptor {
        DisplayDescriptor {
            identity: DisplayIdentity {
                cg_display_id: 1,
                uuid: Some("11111111-1111-1111-1111-111111111111".into()),
                vendor: 0x0610,
                model: 0xA032,
                serial: 0,
                unit: 0,
                builtin: true,
            },
            index: 0,
            name: Some("Built-in Display".into()),
            primary: true,
            logical_rect: desktop_rect(0.0, 0.0, 1440.0, 900.0),
            pixel_size: PixelSize {
                width: 2880,
                height: 1800,
            },
            backing_scale: 2.0,
            rotation_degrees: 0.0,
            mode_id: 10,
            refresh_hz: 120.0,
            online: true,
            active: true,
            asleep: false,
            mirrored_of: None,
        }
    }

    fn external_1x_left(cg_id: u32) -> DisplayDescriptor {
        DisplayDescriptor {
            identity: DisplayIdentity {
                cg_display_id: cg_id,
                uuid: Some("22222222-2222-2222-2222-222222222222".into()),
                vendor: 0x10AC,
                model: 0xD0B1,
                serial: 900_123,
                unit: 1,
                builtin: false,
            },
            index: 1,
            name: Some("External 1080p".into()),
            primary: false,
            logical_rect: desktop_rect(-1920.0, 0.0, 1920.0, 1080.0),
            pixel_size: PixelSize {
                width: 1920,
                height: 1080,
            },
            backing_scale: 1.0,
            rotation_degrees: 0.0,
            mode_id: 20,
            refresh_hz: 60.0,
            online: true,
            active: true,
            asleep: false,
            mirrored_of: None,
        }
    }

    #[test]
    fn reattached_display_matches_by_hardware_identity_never_index_resolution_or_name() {
        let original = external_1x_left(42);
        let mut reattached_same = external_1x_left(99);
        reattached_same.index = 0;
        reattached_same.name = Some("Renamed Monitor".into());
        assert_eq!(
            original
                .identity
                .same_physical_device(&reattached_same.identity),
            DeviceMatch::SameDevice
        );
        assert!(
            !original
                .identity
                .same_live_attachment(&reattached_same.identity)
        );

        // Unserialized external device with identical index, resolution, and
        // name must NOT match as the same physical device.
        let unserialized_a = DisplayIdentity {
            cg_display_id: 42,
            uuid: None,
            vendor: 0x10AC,
            model: 0xD0B1,
            serial: 0,
            unit: 1,
            builtin: false,
        };
        let unserialized_b = DisplayIdentity {
            cg_display_id: 42,
            ..unserialized_a.clone()
        };
        assert_eq!(
            unserialized_a.same_physical_device(&unserialized_b),
            DeviceMatch::Unverifiable
        );
        assert!(!unserialized_a.same_live_attachment(&unserialized_b));

        // Different serial number at the exact same slot is Different.
        let mut impostor = external_1x_left(42);
        impostor.identity.uuid = Some("33333333-3333-3333-3333-333333333333".into());
        impostor.identity.serial = 999_999;
        assert_eq!(
            original.identity.same_physical_device(&impostor.identity),
            DeviceMatch::Different
        );
    }

    #[test]
    fn boundary_spanning_reconciles_negative_origin_and_both_sides_crops() {
        let displays = vec![builtin_2x_primary(), external_1x_left(2)];
        // Window straddles x = 0: 300pt on left 1x display (-300..0), 300pt on
        // right 2x primary (0..300), captured at 2x (1200x800 px).
        let frame = desktop_rect(-300.0, 150.0, 600.0, 400.0);
        let shared =
            reconcile_window_boundary(&frame, &displays, 2.0, (1200, 800), false, None).unwrap();
        assert!(shared.straddles_boundary);
        assert_eq!(shared.slices.len(), 2);

        let left = shared.slices.iter().find(|s| s.display_id == 2).unwrap();
        let right = shared.slices.iter().find(|s| s.display_id == 1).unwrap();
        assert_eq!(
            left.logical_intersection,
            desktop_rect(-300.0, 150.0, 300.0, 400.0)
        );
        assert_eq!(
            left.display_local_rect,
            desktop_rect(1620.0, 150.0, 300.0, 400.0)
        );
        assert_eq!(left.window_local_rect, desktop_rect(0.0, 0.0, 300.0, 400.0));
        assert_eq!(
            left.source_pixel_crop,
            PixelCrop {
                x: 0,
                y: 0,
                width: 600,
                height: 800,
            }
        );
        assert_eq!(
            right.logical_intersection,
            desktop_rect(0.0, 150.0, 300.0, 400.0)
        );
        assert_eq!(
            right.display_local_rect,
            desktop_rect(0.0, 150.0, 300.0, 400.0)
        );
        assert_eq!(
            right.window_local_rect,
            desktop_rect(300.0, 0.0, 300.0, 400.0)
        );
        assert_eq!(
            right.source_pixel_crop,
            PixelCrop {
                x: 600,
                y: 0,
                width: 600,
                height: 800,
            }
        );

        // Points on both sides round-trip across negative and positive x.
        let p_left = shared
            .project_source_pixel((100.0, 200.0), (1200, 800))
            .unwrap();
        assert_eq!(p_left.display_id, 2);
        assert_eq!(p_left.desktop, (-250.0, 250.0));
        assert_eq!(p_left.display_local, (1670.0, 250.0));
        assert_eq!(
            shared.desktop_to_source_pixel(p_left.desktop).unwrap(),
            (100.0, 200.0)
        );

        let p_right = shared
            .project_source_pixel((900.0, 200.0), (1200, 800))
            .unwrap();
        assert_eq!(p_right.display_id, 1);
        assert_eq!(p_right.desktop, (150.0, 250.0));
        assert_eq!(p_right.display_local, (150.0, 250.0));
        assert_eq!(
            shared.desktop_to_source_pixel(p_right.desktop).unwrap(),
            (900.0, 200.0)
        );

        // Under separate Spaces with visible_display_hint = Some(1), the left
        // clipped portion is refused.
        let separate =
            reconcile_window_boundary(&frame, &displays, 2.0, (1200, 800), true, Some(1)).unwrap();
        assert_eq!(
            separate.project_source_pixel((100.0, 200.0), (1200, 800)),
            Err(ProjectionError::ClippedBySeparateSpaces { display_id: 2 })
        );
        assert_eq!(
            separate
                .project_source_pixel((900.0, 200.0), (1200, 800))
                .unwrap()
                .display_id,
            1
        );
    }

    #[test]
    fn topology_diff_detects_swap_primary_reconnect_rotation_scale_space_lock_and_consent() {
        let base = TopologySnapshot {
            displays: vec![builtin_2x_primary(), external_1x_left(2)],
            space: SpaceState {
                space_generation: 1,
                separate_spaces: true,
                active_space_by_display: BTreeMap::from([(1, 10), (2, 20)]),
            },
            session_locked: false,
            consent_generation: 1,
        };

        // Swap primary and flip origins.
        let mut swapped = base.clone();
        swapped.displays[0].primary = false;
        swapped.displays[0].logical_rect = desktop_rect(1920.0, 0.0, 1440.0, 900.0);
        swapped.displays[1].primary = true;
        swapped.displays[1].logical_rect = desktop_rect(0.0, 0.0, 1920.0, 1080.0);
        let reasons = base.diff(&swapped);
        assert!(reasons.contains(&InvalidationReason::PrimaryDisplayChanged));
        assert!(reasons.contains(&InvalidationReason::DisplayOriginChanged));

        // Reconnect external with new CGDirectDisplayID and rotated 90 degrees.
        let mut reconnected = base.clone();
        reconnected.displays[1] = external_1x_left(77);
        reconnected.displays[1].rotation_degrees = 90.0;
        let reasons = base.diff(&reconnected);
        assert!(reasons.contains(&InvalidationReason::DisplayReconnected));
        assert!(reasons.contains(&InvalidationReason::DisplayRotationChanged));

        // Space change + lock + consent change.
        let mut locked = base.clone();
        locked.space.space_generation = 2;
        locked.session_locked = true;
        locked.consent_generation = 2;
        let reasons = base.diff(&locked);
        assert!(reasons.contains(&InvalidationReason::ActiveSpaceChanged));
        assert!(reasons.contains(&InvalidationReason::SessionLocked));
        assert!(reasons.contains(&InvalidationReason::ConsentChanged));

        // Unlock triggers explicit revalidation requirement.
        let mut unlocked = locked.clone();
        unlocked.session_locked = false;
        assert!(
            locked
                .diff(&unlocked)
                .contains(&InvalidationReason::SessionUnlockedNeedsRevalidation)
        );
    }

    #[test]
    fn capture_pixel_to_desktop_uses_half_open_bounds_and_rejects_non_finite_geometry() {
        let left = external_1x_left(2);
        assert_eq!(
            left.capture_pixel_to_desktop((1920.0, 50.0), (1920, 1080)),
            Err(ProjectionError::PointOutOfBounds)
        );
        assert_eq!(
            left.capture_pixel_to_desktop((50.0, 1080.0), (1920, 1080)),
            Err(ProjectionError::PointOutOfBounds)
        );
        assert_eq!(
            left.capture_pixel_to_desktop((1919.0, 1079.0), (1920, 1080)),
            Ok((-1.0, 1079.0))
        );

        let displays = vec![builtin_2x_primary(), left];
        let nan_frame = desktop_rect(f64::NAN, 0.0, 400.0, 300.0);
        assert_eq!(
            reconcile_window_boundary(&nan_frame, &displays, 1.0, (400, 300), false, None),
            Err(ProjectionError::InvalidGeometry)
        );
        let inf_frame = desktop_rect(0.0, 0.0, f64::INFINITY, 300.0);
        assert_eq!(
            reconcile_window_boundary(&inf_frame, &displays, 1.0, (400, 300), false, None),
            Err(ProjectionError::InvalidGeometry)
        );
        // Dominant display honors visible_display_hint under separate Spaces.
        let straddle = desktop_rect(-200.0, 100.0, 400.0, 300.0);
        assert_eq!(
            dominant_display_for_window(&straddle, &displays, true, Some(2))
                .unwrap()
                .identity
                .cg_display_id,
            2
        );
        assert_eq!(
            dominant_display_for_window(&straddle, &displays, false, None)
                .unwrap()
                .identity
                .cg_display_id,
            1
        );
    }
}
