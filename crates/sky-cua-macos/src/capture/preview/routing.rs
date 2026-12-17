//! Continuous-preview routing, bounded secondary locator thumbnails, and
//! generation-based invalidation across macOS display, scale, Space, lock, and
//! connection changes.
//!
//! This module owns continuous-preview routing and expiry while leaving panel
//! ordering (#41), capture exclusion (#132), and one-shot AppShot assembly
//! (#173) with their respective owners. Invalidation coordinates with #173 and
//! the session owner through [`GenerationChangeEvent`] and
//! [`GenerationConsumer`].

mod dispatch;
mod router;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sky_cua_capture::regions::{Region, Rows, Update};
use sky_cua_macos_core::display_topology::{
    BoundaryProjection, DisplayIdentity, InvalidationReason, TopologyFingerprint,
};
use sky_cua_platform::model::RectF;
use sky_cua_platform::process::darwin::ProcessGeneration;

use super::Status;

pub use dispatch::{
    DispatchRefusal, HitTestResult, ObservationTicket, TargetHitTester, ValidatedDispatch, ViewKind,
};
pub use router::{PreviewRouter, RouterMetrics};

/// Opaque identifier for one explicitly authorized share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ShareId(pub u64);

/// Explicitly authorized capture scope. Window-only shares remain strictly
/// window-only even when the window moves to another display or straddles a
/// display boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareKind {
    Window {
        owner: ProcessGeneration,
        window_id: u32,
    },
    Display {
        identity: DisplayIdentity,
    },
}

/// Whether a share currently owns the active full-rate preview budget or is an
/// explicitly shared secondary display eligible only for on-demand locator
/// thumbnails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareRole {
    PrimaryActive,
    SecondaryShared,
}

/// Preview outputs are always read-only; neither primary preview updates nor
/// secondary locator thumbnails ever grant input authority or silently switch
/// the active target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewAuthority {
    ReadOnlyPrimary,
    LocatorOnly,
}

/// Per-scope rate, size, freshness, and idle bounds for the active preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScopeBudget {
    pub active_max_fps: u32,
    pub idle_fps: u32,
    pub idle_downshift_after: Duration,
    pub idle_expiry: Duration,
    pub max_frame_age: Duration,
    pub max_dimensions: (u32, u32),
    pub max_source_pixels: usize,
    pub max_encoded_bytes: usize,
}

impl Default for ScopeBudget {
    fn default() -> Self {
        Self {
            active_max_fps: 30,
            idle_fps: 2,
            idle_downshift_after: Duration::from_secs(1),
            idle_expiry: Duration::from_secs(5),
            max_frame_age: Duration::from_millis(250),
            max_dimensions: (1440, 900),
            max_source_pixels: 16_777_216,
            max_encoded_bytes: 4 << 20,
        }
    }
}

impl ScopeBudget {
    /// Clamps caller-supplied values inside hard upper ceilings so no scope can
    /// request unbounded capture rates or memory.
    #[must_use]
    pub fn clamped(self) -> Self {
        let active_max_fps = self.active_max_fps.clamp(1, 30);
        let idle_fps = self.idle_fps.clamp(1, active_max_fps.min(5));
        Self {
            active_max_fps,
            idle_fps,
            idle_downshift_after: self
                .idle_downshift_after
                .clamp(Duration::from_millis(100), Duration::from_secs(10)),
            idle_expiry: self
                .idle_expiry
                .clamp(Duration::from_millis(500), Duration::from_secs(30)),
            max_frame_age: self
                .max_frame_age
                .clamp(Duration::from_millis(50), Duration::from_millis(500)),
            max_dimensions: (
                self.max_dimensions.0.clamp(64, 1920),
                self.max_dimensions.1.clamp(64, 1200),
            ),
            max_source_pixels: self.max_source_pixels.clamp(1, 16_777_216),
            max_encoded_bytes: self.max_encoded_bytes.clamp(16 * 1024, 4 << 20),
        }
    }
}

/// Bounds for an inexpensive, short-lived locator thumbnail requested on demand
/// for an explicitly shared secondary display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecondaryLocatorBudget {
    pub max_dimensions: (u32, u32),
    pub ttl: Duration,
    pub min_request_interval: Duration,
    pub max_encoded_bytes: usize,
}

impl Default for SecondaryLocatorBudget {
    fn default() -> Self {
        Self {
            max_dimensions: (320, 200),
            ttl: Duration::from_millis(1500),
            min_request_interval: Duration::from_millis(500),
            max_encoded_bytes: 128 * 1024,
        }
    }
}

impl SecondaryLocatorBudget {
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            max_dimensions: (
                self.max_dimensions.0.clamp(64, 320),
                self.max_dimensions.1.clamp(64, 200),
            ),
            ttl: self
                .ttl
                .clamp(Duration::from_millis(100), Duration::from_secs(2)),
            min_request_interval: self
                .min_request_interval
                .clamp(Duration::from_millis(100), Duration::from_secs(5)),
            max_encoded_bytes: self.max_encoded_bytes.clamp(4 * 1024, 256 * 1024),
        }
    }
}

/// Current pacing state for a share's capture stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamPacing {
    Active { fps: u32 },
    IdleDownshifted { fps: u32 },
    Stopped,
}

/// Independent #41 visible-layer scanout probe result. Only an explicit
/// probe result can establish whether the agent overlay is present or absent
/// in physical scanout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanoutOverlayProbe {
    pub visible_in_scanout: bool,
    pub capture_excluded: bool,
}

/// Respects the separate #132 capture-exclusion and #41 visible-layer
/// contracts: an overlay visible in scanout cannot be inferred as absent from
/// a window capture or from display capture pixels without an independent #41
/// visible-layer probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayObservationState {
    /// Window-only captures exclude overlays and other windows by design, so
    /// scanout overlay visibility is unknown from capture pixels alone.
    UnknownFromWindowCapture,
    /// Display capture ran with #132 capture exclusion active, so scanout
    /// overlay visibility cannot be inferred from its absence in the pixels.
    UnknownFromCaptureExcludedDisplay,
    /// Display capture ran without an independent #41 scanout probe, so
    /// scanout overlay visibility is not independently established.
    UnknownFromDisplayCapture,
    /// Independently corroborated by a #41 visible-layer scanout probe.
    IndependentlyObserved {
        visible_in_scanout: bool,
        capture_excluded: bool,
    },
}

impl OverlayObservationState {
    /// True only when an independent #41 visible-layer probe explicitly
    /// confirmed the overlay is absent from scanout.
    #[must_use]
    pub fn proves_scanout_absence(self) -> bool {
        matches!(
            self,
            Self::IndependentlyObserved {
                visible_in_scanout: false,
                ..
            }
        )
    }
}

/// Event published on every mapping, scope, topology, Space, lock, consent, or
/// authority change so #173 and the session owner can invalidate stale state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationChangeEvent {
    pub previous_generation: u64,
    pub new_generation: u64,
    pub reasons: Vec<InvalidationReason>,
    pub affected_shares: Vec<ShareId>,
    pub topology_fingerprint: TopologyFingerprint,
    pub consent_generation: u64,
    pub session_locked: bool,
    pub timestamp_ms: u64,
    pub purged_buffers: usize,
    pub cancelled_encodes: usize,
}

/// Synchronous invalidation listener implemented by #173, the session owner, or
/// a fake consumer in independent tests.
pub trait GenerationConsumer: Send + Sync {
    fn on_generation_change(&self, event: &GenerationChangeEvent);
}

/// Independent fake consumer for testing #173 and session-owner invalidation
/// without coupling to daemon internals.
#[derive(Debug, Default)]
pub struct FakeGenerationConsumer {
    events: Mutex<Vec<GenerationChangeEvent>>,
    current_generation: AtomicU64,
    invalidated_observations: Mutex<Vec<u64>>,
}

impl FakeGenerationConsumer {
    #[must_use]
    pub fn new(initial_generation: u64) -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            current_generation: AtomicU64::new(initial_generation),
            invalidated_observations: Mutex::new(Vec::new()),
        }
    }

    pub fn record_held_observation(&self, generation: u64) {
        self.invalidated_observations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(generation);
    }

    #[must_use]
    pub fn current_generation(&self) -> u64 {
        self.current_generation.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn events(&self) -> Vec<GenerationChangeEvent> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    #[must_use]
    pub fn accepts_observation(&self, observation_generation: u64) -> bool {
        observation_generation == self.current_generation()
    }
}

impl GenerationConsumer for FakeGenerationConsumer {
    fn on_generation_change(&self, event: &GenerationChangeEvent) {
        self.current_generation
            .store(event.new_generation, Ordering::Release);
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(event.clone());
        // Purge any held observations from superseded generations.
        self.invalidated_observations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|&gen_id| gen_id == event.new_generation);
    }
}

/// Exact capture target sent to the underlying stream backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    /// Strictly window-only (`SCContentFilter::initWithDesktopIndependentWindow`).
    Window {
        owner: ProcessGeneration,
        window_id: u32,
    },
    /// Whole explicitly shared display (`SCContentFilter::initWithDisplay_excludingWindows`).
    Display {
        display_id: u32,
        identity: DisplayIdentity,
    },
}

/// Handle returned by a [`CaptureStreamBackend`] for one live stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamHandle(pub u64);

/// Raw BGRA frame delivered by a stream or on-demand secondary grab.
#[derive(Debug, Clone)]
pub struct RawBgraFrame {
    pub generation: u64,
    pub display_id: u32,
    pub window_id: Option<u32>,
    pub owner: Option<ProcessGeneration>,
    pub presented: Duration,
    pub logical_rect: RectF,
    pub scale: f64,
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
    pub capture_excluded_overlay: bool,
    /// Optional independent #41 scanout overlay probe result. When `None`,
    /// overlay visibility in scanout is never inferred as absent.
    pub scanout_overlay_probe: Option<ScanoutOverlayProbe>,
}

impl RawBgraFrame {
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.bgra.len()
    }
}

impl Rows for RawBgraFrame {
    fn row(&self, y: usize) -> Option<&[u8]> {
        let row_bytes = self.width as usize * 4;
        let start = y.checked_mul(row_bytes)?;
        let end = start.checked_add(row_bytes)?;
        self.bgra.get(start..end)
    }
}

/// Backend interface abstracting live ScreenCaptureKit streams and synthetic
/// multi-display test fixtures behind the same routing engine.
pub trait CaptureStreamBackend: Send + Sync {
    fn start_stream(
        &self,
        share_id: ShareId,
        target: CaptureTarget,
        fps: u32,
        generation: u64,
    ) -> Result<StreamHandle, Status>;

    fn set_stream_fps(&self, handle: StreamHandle, fps: u32) -> Result<(), Status>;

    fn set_stream_generation(&self, _handle: StreamHandle, _generation: u64) -> Result<(), Status> {
        Ok(())
    }

    fn stop_stream(&self, handle: StreamHandle);

    fn grab_secondary_thumbnail_frame(
        &self,
        display_id: u32,
        identity: &DisplayIdentity,
        generation: u64,
        now: Duration,
    ) -> Result<RawBgraFrame, Status>;

    fn active_stream_count(&self) -> usize;

    fn captured_frames_by_display(&self) -> BTreeMap<u32, u64> {
        BTreeMap::new()
    }
}

/// Primary active preview update reusing #175's bounded `Update` interface.
#[derive(Debug, Clone)]
pub struct RoutedUpdate {
    pub share_id: ShareId,
    pub generation: u64,
    pub authority: PreviewAuthority,
    pub overlay: OverlayObservationState,
    pub boundary: Option<BoundaryProjection>,
    pub pacing: StreamPacing,
    pub frame_age: Duration,
    pub update: Update,
}

/// Inexpensive, short-lived locator thumbnail for an explicitly shared
/// secondary display. Never grants authority and never switches target.
#[derive(Debug, Clone, PartialEq)]
pub struct SecondaryLocatorThumbnail {
    pub share_id: ShareId,
    pub display_id: u32,
    pub display_identity: DisplayIdentity,
    pub generation: u64,
    pub presented: Duration,
    pub issued_at: Duration,
    pub expires_at: Duration,
    pub logical_rect: RectF,
    pub region: Region,
    pub authority: PreviewAuthority,
    pub overlay: OverlayObservationState,
}

impl SecondaryLocatorThumbnail {
    /// True only while this thumbnail belongs to the current mapping
    /// generation and has not expired. Even when usable for display/location,
    /// it can NEVER be used to dispatch input.
    #[must_use]
    pub fn is_usable(&self, current_generation: u64, now: Duration) -> bool {
        self.generation == current_generation && now < self.expires_at
    }
}

/// Errors returned by [`PreviewRouter`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingError {
    SessionLocked,
    RevalidationRequired,
    ConsentRevoked,
    ShareNotFound(ShareId),
    ShareRevoked(ShareId),
    ShareLost(ShareId),
    UnsharedDisplay(u32),
    UnverifiableDisplayIdentity,
    DisplayUnavailable(u32),
    WindowUnavailable(u32),
    WindowBlockedBySheet(u32),
    NotASecondaryDisplay(ShareId),
    RateLimited { retry_after: Duration },
    FrameStale,
    NoFrameAvailable(Status),
    StreamExpired,
    Invalidated,
    SourceMismatch,
    EncodeFailed(String),
    Backend(Status),
}
