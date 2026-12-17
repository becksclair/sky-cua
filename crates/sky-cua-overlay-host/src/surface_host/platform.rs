//! The seam between the platform-neutral surface host and a native windowing
//! adapter.
//!
//! The host owns everything that is the same on every desktop: the protocol,
//! the motion driver, the per-output scene mapping, the wgpu renderer, and
//! capability reporting. A [`SurfacePlatform`] owns only the native surfaces
//! (one per output), their geometry, the frame hand-off to the windowing
//! system, the hide-for-capture barrier mechanism, and the system-cursor and
//! pointer-telemetry adapters that exist on that desktop.

use std::time::Duration;

use anyhow::Result;
use sky_cua_platform::model::{AgentCursorBackendKind, AgentCursorPointerTrackingBackendKind};

use super::geometry::{OutputGeometry, PointerTrackingBounds};
use crate::system_cursor::{SystemCursorAdapter, SystemPointerPosition};

/// One native overlay surface as the host sees it for a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceSlot {
    /// The native surface still exists.
    pub open: bool,
    /// The surface is open and the windowing system has made it drawable.
    pub ready: bool,
    /// The surface is bound to one output. `false` only for an output-less
    /// fallback surface, which takes desktop-logical points raw.
    pub has_output: bool,
    /// Surface size in logical pixels.
    pub width: u32,
    pub height: u32,
    /// Geometry of the output this surface covers, when known.
    pub geometry: Option<OutputGeometry>,
}

impl SurfaceSlot {
    /// Open and drawable: the surface takes part in rendering and coverage.
    pub fn active(&self) -> bool {
        self.open && self.ready
    }
}

/// Which renderer the platform's configuration asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
// Only the layer-shell platform has a renderer setting.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum RendererRequest {
    /// Use wgpu when it initializes; otherwise report unsupported.
    Auto,
    /// Require wgpu; an initialization failure is an error.
    Wgpu,
    /// A retired renderer was requested; the reason names it.
    Unsupported(String),
}

/// What changed in the native surface set since the host last asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum SurfaceChange {
    None,
    /// An output appeared that has no surface. The host fails closed.
    CoverageLost,
    /// The platform replaced every surface. The host rebuilds its wgpu
    /// surfaces from fresh raw handles and keeps its renderer.
    Replaced,
}

/// Structured pointer-telemetry state for capability reporting.
#[derive(Debug, Clone, Copy)]
pub struct PointerTrackingInfo<'a> {
    pub backend: AgentCursorPointerTrackingBackendKind,
    pub exact: bool,
    pub reason: Option<&'a str>,
}

pub trait SurfacePlatform: std::fmt::Debug {
    /// The backend kind this platform reports in capabilities.
    fn backend_kind(&self) -> AgentCursorBackendKind;

    /// Lead sentence of the capability reason, naming the native mechanism.
    fn describe(&self, open_surfaces: usize) -> String;

    fn surface_count(&self) -> usize;

    /// Cheap snapshot of one surface. Called several times per frame, so it
    /// must not allocate or query the windowing system.
    fn slot(&self, index: usize) -> SurfaceSlot;

    /// Stable screen identifier for the output at `index`, used by presentation-time
    /// guidance screen validation and output-local anchoring.
    fn surface_screen_id(&self, _index: usize) -> Option<String> {
        None
    }

    /// Whether the session screen is currently locked. Guidance annotations
    /// never remain visible over a lock screen.
    fn screen_locked(&self) -> bool {
        false
    }

    /// Queries the live window-server state of `window_id` for presentation-time
    /// guidance validation (presence, active Space, owner PID, bounds, ambiguity).
    fn target_live_state(&self, _window_id: &str) -> Option<crate::guidance::TargetLiveState> {
        None
    }

    /// Outputs the windowing system currently advertises. It can exceed the
    /// surface count after a hot-plug the platform has not covered.
    fn advertised_output_count(&self) -> usize;

    /// Raw handles for one surface's wgpu surface.
    ///
    /// The platform keeps the native objects behind them alive until the host
    /// drops their wgpu surfaces, including after a native replacement.
    fn raw_handles(
        &self,
        index: usize,
    ) -> Result<(wgpu::rwh::RawDisplayHandle, wgpu::rwh::RawWindowHandle)>;

    fn requested_renderer(&self) -> RendererRequest;

    /// Blocks until at least one surface is drawable, or fails.
    fn prime(&mut self) -> Result<()>;

    /// Reports and clears any surface-set change since the last call.
    /// Defer reporting a replacement while the host cannot rebuild its
    /// wgpu surfaces. The platform may still replace its native surfaces.
    fn take_surface_change(&mut self, can_rebuild_wgpu_surfaces: bool) -> SurfaceChange;

    /// Native surfaces changed while the renderer was still using the old ones.
    fn surface_replacement_pending(&self) -> bool {
        false
    }

    /// Called once per frame before any surface is prepared. `visible` is
    /// whether the overlay holds a visible state. Returns whether the host
    /// should render this frame.
    ///
    /// The host advances its motion driver only after this returns `true`,
    /// so a platform must return `false` for a visible frame that none of
    /// its surfaces can take (surfaces still coming on screen, or all of
    /// them covered): the driver then stays where the last shown frame
    /// left it. The host itself covers the case its slots already show,
    /// that no surface is drawable. A platform that takes its surfaces off
    /// screen while hidden also returns `false` for hidden frames, to skip
    /// the GPU work entirely.
    fn begin_frame(&mut self, visible: bool) -> bool;

    /// Stacks the surfaces directly above the window that `window_handle`
    /// names, so the windows in front of it also cover the cursor, or above
    /// every application window when it names none. A platform that cannot
    /// stack its surfaces with application windows ignores it.
    fn set_stacking_target(&mut self, _window_handle: Option<&str>) {}

    /// Re-verifies window stacking on idle ticks while static marks remain
    /// presented without requiring a GPU redraw. Returns `true` when stacking
    /// changed in a way that requires a fresh draw/hide cycle (for example,
    /// the target vanished or moved to a different display).
    fn maintain_stacking(&mut self) -> bool {
        false
    }

    /// A window-scoped cursor and its feedback may be clipped to one output.
    /// The other surfaces still take frames to clear their previous contents.
    fn shows_cursor_on(&self, _index: usize) -> bool {
        true
    }

    /// The window server needs a run-loop turn before newly shown
    /// surfaces can take their first frame.
    fn awaiting_order_in(&self) -> bool {
        false
    }

    /// A known missing target prevents presentation until a later tick.
    fn waiting_for_target(&self) -> bool {
        false
    }

    /// Whether the host acquires frames on a thread of its own. A platform
    /// whose windowing system can hold a frame acquire for a long time opts
    /// in, so the host's thread keeps serving requests meanwhile; a frame
    /// whose acquire is still running is skipped, and the motion driver is
    /// not advanced for it. Its frames are dropped unpresented when they
    /// arrive, which only a backend that returns dropped frames tolerates
    /// (Metal does; Vulkan does not).
    fn acquires_frames_off_thread(&self) -> bool {
        false
    }

    /// Per-surface hand-off before the renderer draws into it.
    fn prepare_surface(&mut self, index: usize, width: u32, height: u32, render_scale: f32);

    /// Commits the frame to the windowing system and processes its events.
    /// `presented` means at least one surface took the frame.
    fn finish_frame(&mut self, presented: bool) -> Result<()>;

    /// Releases native surfaces the platform replaced. The host calls it once
    /// it has rebuilt its wgpu surfaces and while no frame acquire is running
    /// on another thread, because such an acquire may still read a replaced
    /// surface's window.
    fn release_replaced_surfaces(&mut self) {}

    /// Whether the windowing system keeps these surfaces out of screen
    /// captures while they stay on screen. When it does, the service does not
    /// hide the overlay around a capture.
    fn excluded_from_capture(&self) -> bool {
        false
    }

    /// The host failed closed after a render error and will present nothing
    /// more. A platform whose surfaces keep showing their last frame takes
    /// them off screen here.
    fn fail_closed(&mut self) {}

    /// Arms the hide-for-capture barrier for the frame about to be rendered.
    fn begin_capture_barrier(&mut self);

    /// Blocks until the hidden frame is what a capture would read, or fails
    /// after the platform's bound. A failure leaves the barrier cleared.
    fn wait_for_capture_barrier(&mut self) -> Result<()>;

    fn clear_capture_barrier(&mut self);

    fn system_cursor(&self) -> &SystemCursorAdapter;

    fn system_cursor_mut(&mut self) -> &mut SystemCursorAdapter;

    /// Starts pointer telemetry once the host knows the desktop bounds.
    fn start_pointer_tracking(&mut self, bounds: Option<PointerTrackingBounds>);

    fn pointer_tracking(&self) -> PointerTrackingInfo<'_>;

    /// The newest system pointer position since the last call, if telemetry
    /// is running and the pointer moved.
    fn latest_pointer_position(&mut self) -> Option<SystemPointerPosition>;

    /// Waits between frames: inside a held request (the arrival barrier),
    /// and between ticks in a serve loop that has no event source of its own.
    /// A platform with a native event loop services it here instead of
    /// sleeping.
    fn wait(&mut self, duration: Duration);
}
