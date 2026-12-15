//! Host teardown while a frame acquire may still be running.
//!
//! The acquire reads its surface's native window from the worker thread, and
//! a windowing system can hold it for longer than shutdown may take. Teardown
//! therefore neither waits for it nor releases the windows under it.

use std::{
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
};

use super::{OverlaySurfaceHost, platform::SurfacePlatform};
use crate::renderer::AcquireWorker;

/// Owns the platform and drops it, unless an acquire outlives the host.
#[derive(Debug)]
pub(super) struct PlatformOwner<P> {
    platform: ManuallyDrop<P>,
    leak: bool,
}

impl<P> PlatformOwner<P> {
    pub(super) fn new(platform: P) -> Self {
        Self {
            platform: ManuallyDrop::new(platform),
            leak: false,
        }
    }
}

impl<P> Deref for PlatformOwner<P> {
    type Target = P;

    fn deref(&self) -> &P {
        &self.platform
    }
}

impl<P> DerefMut for PlatformOwner<P> {
    fn deref_mut(&mut self) -> &mut P {
        &mut self.platform
    }
}

impl<P> Drop for PlatformOwner<P> {
    fn drop(&mut self) {
        if !self.leak {
            // SAFETY: this is the only place that drops the platform, and
            // nothing can use it afterwards.
            unsafe { ManuallyDrop::drop(&mut self.platform) };
        }
    }
}

/// Runs before the fields drop. Only a host that has shown the overlay can
/// have an acquire running, and such a host is dropped as its process exits,
/// so the leaked platform, with its current and replaced windows, lasts only
/// until then. The worker does not hold up the exit: nothing joins it, and
/// dropping its handle ends it after the acquire.
impl<P: SurfacePlatform> Drop for OverlaySurfaceHost<P> {
    fn drop(&mut self) {
        if self
            .acquire_worker
            .as_mut()
            .is_some_and(AcquireWorker::settle)
        {
            // A leaked platform does not run the drop that would take its
            // surfaces off screen.
            self.platform.fail_closed();
            self.platform.leak = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, time::Duration};

    use anyhow::Result;
    use sky_cua_platform::model::{AgentCursorBackendKind, AgentOverlayHostLifecycleState};

    use super::*;
    use crate::{
        GestureEventTracker,
        cursor_motion::CursorMotionDriver,
        renderer::{CursorImage, WgpuOverlayInstance},
        surface_host::{
            geometry::PointerTrackingBounds,
            platform::{PointerTrackingInfo, RendererRequest, SurfaceChange, SurfaceSlot},
            presentation::Presentation,
            renderer_selection::SelectedRenderer,
        },
        system_cursor::{SystemCursorAdapter, SystemPointerPosition},
    };

    /// Records how the host lets go of it. Teardown calls nothing else.
    #[derive(Debug)]
    struct FakePlatform {
        calls: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Drop for FakePlatform {
        fn drop(&mut self) {
            self.calls.borrow_mut().push("released");
        }
    }

    impl SurfacePlatform for FakePlatform {
        fn fail_closed(&mut self) {
            self.calls.borrow_mut().push("off screen");
        }

        fn system_cursor(&self) -> &SystemCursorAdapter {
            unreachable!()
        }

        fn system_cursor_mut(&mut self) -> &mut SystemCursorAdapter {
            unreachable!()
        }

        fn backend_kind(&self) -> AgentCursorBackendKind {
            unreachable!()
        }

        fn describe(&self, _open_surfaces: usize) -> String {
            unreachable!()
        }

        fn surface_count(&self) -> usize {
            unreachable!()
        }

        fn slot(&self, _index: usize) -> SurfaceSlot {
            unreachable!()
        }

        fn advertised_output_count(&self) -> usize {
            unreachable!()
        }

        fn raw_handles(
            &self,
            _index: usize,
        ) -> Result<(wgpu::rwh::RawDisplayHandle, wgpu::rwh::RawWindowHandle)> {
            unreachable!()
        }

        fn requested_renderer(&self) -> RendererRequest {
            unreachable!()
        }

        fn prime(&mut self) -> Result<()> {
            unreachable!()
        }

        fn take_surface_change(&mut self, _can_rebuild_wgpu_surfaces: bool) -> SurfaceChange {
            unreachable!()
        }

        fn begin_frame(&mut self, _visible: bool) -> bool {
            unreachable!()
        }

        fn prepare_surface(&mut self, _: usize, _: u32, _: u32, _: f32) {
            unreachable!()
        }

        fn finish_frame(&mut self, _presented: bool) -> Result<()> {
            unreachable!()
        }

        fn begin_capture_barrier(&mut self) {
            unreachable!()
        }

        fn wait_for_capture_barrier(&mut self) -> Result<()> {
            unreachable!()
        }

        fn clear_capture_barrier(&mut self) {
            unreachable!()
        }

        fn start_pointer_tracking(&mut self, _bounds: Option<PointerTrackingBounds>) {
            unreachable!()
        }

        fn pointer_tracking(&self) -> PointerTrackingInfo<'_> {
            unreachable!()
        }

        fn latest_pointer_position(&mut self) -> Option<SystemPointerPosition> {
            unreachable!()
        }

        fn wait(&mut self, _duration: Duration) {
            unreachable!()
        }
    }

    /// Drops a host with this worker and returns how its platform was let go.
    fn tear_down(acquire_worker: Option<AcquireWorker>) -> Vec<&'static str> {
        let calls = Rc::default();
        drop(OverlaySurfaceHost {
            acquire_worker,
            renderer: SelectedRenderer::Unsupported { reason: None },
            surface_guards: Vec::new(),
            instance: WgpuOverlayInstance::new(),
            cursor: CursorImage::load().expect("load cursor"),
            state: None,
            lifecycle_state: AgentOverlayHostLifecycleState::BackendReady,
            gesture_tracker: GestureEventTracker::default(),
            motion: CursorMotionDriver::new(),
            last_motion: None,
            frames_submitted: 0,
            last_frame_submission_us: None,
            presentation: Presentation::default(),
            unplayed_gesture: None,
            platform: PlatformOwner::new(FakePlatform {
                calls: Rc::clone(&calls),
            }),
        });
        calls.take()
    }

    #[test]
    fn a_running_acquire_keeps_the_native_windows_past_teardown() {
        let (worker, _running) = AcquireWorker::with_running_acquire();
        assert_eq!(tear_down(Some(worker)), ["off screen"]);
    }

    #[test]
    fn teardown_releases_the_platform_when_no_acquire_is_running() {
        let (worker, running) = AcquireWorker::with_running_acquire();
        drop(running);
        assert_eq!(tear_down(Some(worker)), ["released"]);
        // A platform that acquires on the host's own thread.
        assert_eq!(tear_down(None), ["released"]);
    }
}
