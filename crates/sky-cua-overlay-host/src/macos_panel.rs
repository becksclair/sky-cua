//! The macOS panel platform for the overlay surface host.
//!
//! One borderless, non-activating `NSPanel` per screen: transparent,
//! click-through (`ignoresMouseEvents`), non-shareable where capture exclusion
//! is supported, and stacked above the target or at screen-saver level when
//! unscoped. Panels join all Spaces, including full-screen applications.
//! Each panel's content view carries the Metal layer wgpu renders into.
//! This module owns the application object, panels, per-screen geometry
//! snapshot and capture barrier. Protocol, motion, scene mapping and rendering live in
//! [`crate::surface_host`].
//!
//! AppKit is main-thread only, so the platform exists only on the main thread
//! and the whole host (socket handling included) runs there. Only public
//! AppKit, CoreGraphics, and CoreFoundation interfaces are used.
//!
//! The host's coordinate space is `desktop_logical`: global points with a
//! top-left origin, the space of CoreGraphics display bounds, Accessibility,
//! and CGEvent. AppKit screen frames (bottom-left origin) are used only to
//! place each panel on its own screen; all scene geometry comes from
//! `CGDisplayBounds`.

use std::{
    cell::Cell,
    ptr::NonNull,
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use block2::RcBlock;
use objc2::{
    MainThreadMarker, MainThreadOnly,
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy,
    NSApplicationDidChangeScreenParametersNotification, NSBackingStoreType, NSColor,
    NSNormalWindowLevel, NSPanel, NSScreen, NSScreenSaverWindowLevel, NSView,
    NSWindowAnimationBehavior, NSWindowCollectionBehavior, NSWindowLevel, NSWindowOcclusionState,
    NSWindowOrderingMode, NSWindowSharingType, NSWindowStyleMask,
};
use objc2_core_graphics::CGSessionCopyCurrentDictionary;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol, NSProcessInfo};
use sky_cua_platform::model::{
    AgentCursorBackendKind, AgentCursorPointerTrackingBackendKind,
    AgentCursorSystemCursorBackendKind,
};

use crate::{
    surface_host::{
        OverlaySurfaceHost,
        geometry::{OutputGeometry, PointerTrackingBounds},
        platform::{
            PointerTrackingInfo, RendererRequest, SurfaceChange, SurfacePlatform, SurfaceSlot,
        },
    },
    system_cursor::{SystemCursorAdapter, SystemPointerPosition},
};

mod display;
mod presence;
pub mod run_loop;
mod stacking;

use display::ScreenInfo;
use presence::{FrameEnd, FrameStart, PanelPresence};
use stacking::StackingRepair;

/// How long a capture hide waits for the window server to report the panels
/// off screen.
const BARRIER_TIMEOUT: Duration = Duration::from_millis(1500);
const BARRIER_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// The first macOS major version on which a non-shareable window is proven to
/// stay out of ScreenCaptureKit captures (checked on 27.2). Earlier versions
/// are unverified, and ScreenCaptureKit is reported to capture such windows
/// on some of them, so there the host claims no exclusion and the service
/// keeps hiding the overlay around its captures.
const CAPTURE_EXCLUSION_VERIFIED_FROM_MACOS: isize = 27;

/// Runs `work` inside an autorelease pool. The host's main thread never runs
/// `NSApplication::run`, so nothing else drains the temporaries AppKit
/// autoreleases during the host's own calls; every entry into the backend is
/// wrapped in a pool instead.
pub fn with_autorelease_pool<R>(work: impl FnOnce() -> R) -> R {
    objc2::rc::autoreleasepool(|_| work())
}

/// Development switch. `off` creates shareable panels, so screenshots and
/// recordings show the overlay for visual debugging; the host then reports no
/// capture exclusion and the service hides the overlay around its own
/// captures instead. Not an operator setting: the default is the deliberate
/// product behaviour (see `create_panel`).
const CAPTURE_EXCLUSION_ENV: &str = "SKY_CUA_OVERLAY_CAPTURE_EXCLUSION";

const SYSTEM_CURSOR_REASON: &str = "macOS lets only the frontmost application hide the pointer through public interfaces, and the click-through overlay never becomes frontmost, so the system pointer stays visible";
const POINTER_TRACKING_REASON: &str =
    "not used on macOS: the system pointer stays visible, so the agent cursor does not follow it";

/// How often a visible overlay verifies that its panels are still directly
/// above the stacking target. Raising the target within its application puts
/// it in front of the panels; this bounds how long the cursor stays hidden
/// behind it.
const STACKING_CHECK_INTERVAL: Duration = Duration::from_millis(100);

pub type MacosPanelOverlayBackend = OverlaySurfaceHost<MacosPanelPlatform>;

/// Creates one overlay panel per screen and starts the surface host on them.
/// Fails off the main thread and outside a window-server login session.
pub fn connect() -> Result<MacosPanelOverlayBackend> {
    OverlaySurfaceHost::start(MacosPanelPlatform::connect()?)
}

pub struct MacosPanelPlatform {
    mtm: MainThreadMarker,
    app: Retained<NSApplication>,
    panels: Vec<OverlayPanel>,
    /// Ordered-out panels kept alive until the host drops their wgpu surfaces.
    retired: Vec<OverlayPanel>,
    panels_replaced: bool,
    presence: PanelPresence,
    /// Whether the panels are non-shareable, and so left out of captures.
    capture_excluded: bool,
    /// The visibility the current frame was begun with.
    frame_visible: bool,
    /// Set after a screen change or when panel creation needs a retry.
    panels_need_rebuild: Rc<Cell<bool>>,
    screens_observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    system_cursor: SystemCursorAdapter,
    /// The window the panels are stacked directly above, or `None` for the
    /// overlay level above every application window.
    stacking_target: Option<u32>,
    separate_spaces: bool,
    target_panel: Option<u32>,
    /// When the panels' place above `stacking_target` was last verified.
    stacking_checked: Option<Instant>,
    stacking_repair: StackingRepair,
}

struct OverlayPanel {
    panel: Retained<NSPanel>,
    view: Retained<NSView>,
    /// CoreGraphics display identifier (`NSScreenNumber`).
    display_id: u32,
    /// The panel's window-server identifier.
    window_id: Option<u32>,
    geometry: OutputGeometry,
    width: u32,
    height: u32,
}

impl std::fmt::Debug for MacosPanelPlatform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MacosPanelPlatform")
            .field(
                "screens",
                &self
                    .panels
                    .iter()
                    .map(|panel| panel.geometry)
                    .collect::<Vec<_>>(),
            )
            .field("presence", &self.presence)
            .finish_non_exhaustive()
    }
}

impl MacosPanelPlatform {
    fn connect() -> Result<Self> {
        let mtm = MainThreadMarker::new()
            .context("the macOS overlay panel must be created on the main thread")?;
        // Outside a login session (an SSH shell, a launch daemon) there is no
        // window server to connect to, and creating the application object
        // would abort the process instead of returning an error.
        if CGSessionCopyCurrentDictionary().is_none() {
            bail!("no window server session is available to this process");
        }
        let app = NSApplication::sharedApplication(mtm);
        // A prohibited application has no Dock icon or menu bar and can never
        // become active. An accessory application can: one launched by
        // another process was observed taking activation from the user's
        // frontmost application (macOS 27.2).
        app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
        app.finishLaunching();

        let capture_excluded = capture_exclusion_enabled(
            std::env::var(CAPTURE_EXCLUSION_ENV).ok().as_deref(),
            NSProcessInfo::processInfo()
                .operatingSystemVersion()
                .majorVersion,
        );
        let panels = create_panels(mtm, capture_excluded)?;
        let panels_need_rebuild = Rc::new(Cell::new(false));
        let screens_observer = observe_screen_changes(Rc::clone(&panels_need_rebuild));
        Ok(Self {
            mtm,
            app,
            panels,
            retired: Vec::new(),
            panels_replaced: false,
            presence: PanelPresence::OrderedOut,
            capture_excluded,
            frame_visible: false,
            panels_need_rebuild,
            screens_observer,
            system_cursor: SystemCursorAdapter::unsupported_with_backend(
                AgentCursorSystemCursorBackendKind::MacosNative,
                SYSTEM_CURSOR_REASON,
            ),
            stacking_target: None,
            separate_spaces: NSScreen::screensHaveSeparateSpaces(mtm),
            target_panel: None,
            stacking_checked: None,
            stacking_repair: StackingRepair::default(),
        })
    }

    /// Delivers the application's queued events. The panels take no input, so
    /// this is housekeeping that keeps the window server's view of the process
    /// responsive.
    pub fn dispatch_app_events(&mut self) {
        run_loop::dispatch_app_events(&self.app);
    }

    /// Orders every panel in at its place: directly above the stacking
    /// target, or in front at the overlay level.
    fn order_in(&mut self) {
        for entry in &self.panels {
            match self.stacking_target {
                Some(target) => entry
                    .panel
                    .orderWindow_relativeTo(NSWindowOrderingMode::Above, target as isize),
                None => entry.panel.orderFrontRegardless(),
            }
        }
        self.stacking_checked = Some(Instant::now());
    }

    fn panel_level(&self) -> NSWindowLevel {
        if self.stacking_target.is_some() {
            NSNormalWindowLevel
        } else {
            NSScreenSaverWindowLevel
        }
    }

    /// AppKit can put a panel above unrelated windows when asked to order it
    /// above an absent target. Check before the first order and on a target
    /// change, then periodically even while covered or waiting for the target.
    fn sync_stacking(&mut self) -> bool {
        let Some(target) = self.stacking_target else {
            return true;
        };
        let ordered_out = self.presence == PanelPresence::OrderedOut;
        if self
            .stacking_checked
            .is_some_and(|checked| checked.elapsed() < STACKING_CHECK_INTERVAL)
        {
            return !ordered_out;
        }

        let panels: Vec<_> = self
            .panels
            .iter()
            .filter_map(|entry| Some((entry.window_id?, entry.geometry)))
            .collect();
        let Some(placement) =
            display::placement_above(target, &panels, self.separate_spaces, self.mtm)
        else {
            if !ordered_out {
                // No transparent frame was presented. Retire the old image
                // so it can't flash when another target becomes available.
                self.order_out();
                self.panels_need_rebuild.set(true);
            }
            self.stacking_checked = Some(Instant::now());
            return false;
        };
        self.stacking_checked = Some(Instant::now());
        self.target_panel = placement.cursor_panel;
        if !ordered_out && self.stacking_repair.needs_order(placement.order) {
            self.order_in();
        }
        true
    }

    fn order_out(&mut self) {
        for entry in &self.panels {
            entry.panel.orderOut(None);
        }
        self.presence = PanelPresence::OrderedOut;
        self.stacking_checked = None;
        self.stacking_repair.reset();
    }

    fn window_ids(&self) -> Vec<u32> {
        self.panels
            .iter()
            .filter_map(|entry| entry.window_id)
            .collect()
    }

    fn rebuild_panels(&mut self) {
        self.panels_need_rebuild.set(true);
        let Ok(panels) = create_panels(self.mtm, self.capture_excluded) else {
            return;
        };
        let level = self.panel_level();
        for entry in &panels {
            entry.panel.setLevel(level);
        }
        // Ordering the old panels out also ends an acquire blocked on them
        // within about 10 ms.
        if self.presence != PanelPresence::OrderedOut {
            self.order_out();
        }
        let replaced = std::mem::replace(&mut self.panels, panels);
        self.retired.extend(replaced);
        self.panels_replaced = true;
        self.panels_need_rebuild.set(false);
    }
}

impl Drop for MacosPanelPlatform {
    fn drop(&mut self) {
        let observer: &AnyObject = (*self.screens_observer).as_ref();
        // SAFETY: the observer token came from this notification center.
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(observer) };
        self.order_out();
    }
}

impl SurfacePlatform for MacosPanelPlatform {
    fn backend_kind(&self) -> AgentCursorBackendKind {
        AgentCursorBackendKind::MacosPanel
    }

    fn describe(&self, open_surfaces: usize) -> String {
        format!("macOS overlay panel active on {open_surfaces} screen(s)")
    }

    fn surface_count(&self) -> usize {
        self.panels.len()
    }

    fn slot(&self, index: usize) -> SurfaceSlot {
        let Some(entry) = self.panels.get(index) else {
            return SurfaceSlot {
                open: false,
                ready: false,
                has_output: false,
                width: 1,
                height: 1,
                geometry: None,
            };
        };
        SurfaceSlot {
            open: true,
            ready: true,
            has_output: true,
            width: entry.width,
            height: entry.height,
            geometry: Some(entry.geometry),
        }
    }

    fn surface_screen_id(&self, index: usize) -> Option<String> {
        self.panels
            .get(index)
            .map(|entry| entry.display_id.to_string())
    }

    fn screen_locked(&self) -> bool {
        session_screen_is_locked()
    }

    fn target_live_state(&self, window_id: &str) -> Option<crate::guidance::TargetLiveState> {
        let target = window_id.parse::<u32>().ok()?;
        let panels: Vec<_> = self
            .panels
            .iter()
            .filter_map(|entry| Some((entry.window_id?, entry.display_id, entry.geometry)))
            .collect();
        display::target_window_live_state(target, &panels, self.separate_spaces, self.mtm)
    }

    fn advertised_output_count(&self) -> usize {
        // Every screen has a panel: a change in the screen set replaces the
        // panels before the next frame is drawn.
        self.panels.len()
    }

    fn raw_handles(
        &self,
        index: usize,
    ) -> Result<(wgpu::rwh::RawDisplayHandle, wgpu::rwh::RawWindowHandle)> {
        let entry = self
            .panels
            .get(index)
            .context("overlay panel index is out of range")?;
        let view = NonNull::from(&*entry.view).cast();
        Ok((
            wgpu::rwh::RawDisplayHandle::AppKit(wgpu::rwh::AppKitDisplayHandle::new()),
            wgpu::rwh::RawWindowHandle::AppKit(wgpu::rwh::AppKitWindowHandle::new(view)),
        ))
    }

    fn requested_renderer(&self) -> RendererRequest {
        RendererRequest::Auto
    }

    fn prime(&mut self) -> Result<()> {
        // A panel's content view is drawable as soon as it exists.
        Ok(())
    }

    fn take_surface_change(&mut self, can_rebuild_wgpu_surfaces: bool) -> SurfaceChange {
        if self.panels_need_rebuild.get() {
            self.rebuild_panels();
        }
        if can_rebuild_wgpu_surfaces && std::mem::take(&mut self.panels_replaced) {
            SurfaceChange::Replaced
        } else {
            SurfaceChange::None
        }
    }

    fn surface_replacement_pending(&self) -> bool {
        self.panels_replaced
    }

    fn begin_frame(&mut self, visible: bool) -> bool {
        self.frame_visible = visible;
        if self.presence == PanelPresence::OrderedOut && self.panels_need_rebuild.get() {
            return false;
        }

        if visible && !self.sync_stacking() {
            return false;
        }

        let (presence, start) = self.presence.begin_frame(
            visible,
            // The renderer skips a window AppKit reports as occluded (wgpu's
            // Metal backend reads this same property before it asks for a
            // drawable), so a frame can land only while at least one panel is
            // not. AppKit updates the property on run loop turns, and none
            // happens between here and the draw.
            || {
                self.panels.iter().any(|entry| {
                    entry
                        .panel
                        .occlusionState()
                        .contains(NSWindowOcclusionState::Visible)
                })
            },
            || {
                // An unavailable window list must not keep the overlay dark.
                let window_ids = self.window_ids();
                display::windows_on_screen(&window_ids)
                    .is_none_or(|count| count == window_ids.len())
            },
        );
        self.presence = presence;
        match start {
            FrameStart::Draw => true,
            FrameStart::Skip => false,
            FrameStart::OrderIn => {
                self.order_in();
                false
            }
        }
    }

    fn set_stacking_target(&mut self, window_handle: Option<&str>) {
        let target = window_handle.and_then(|handle| handle.parse::<u32>().ok());
        if target == self.stacking_target {
            return;
        }
        self.stacking_target = target;
        self.target_panel = None;
        self.stacking_checked = None;
        self.stacking_repair.reset();
        let level = self.panel_level();
        for entry in &self.panels {
            entry.panel.setLevel(level);
        }
        if target.is_none() && self.presence != PanelPresence::OrderedOut {
            self.order_in();
        }
    }

    fn maintain_stacking(&mut self) -> bool {
        if self.stacking_target.is_none() || self.presence == PanelPresence::OrderedOut {
            return false;
        }
        let previous_panel = self.target_panel;
        let ok = self.sync_stacking();
        !ok || self.target_panel != previous_panel
    }

    fn shows_cursor_on(&self, index: usize) -> bool {
        // With separate Spaces the window server clips a spanning window to
        // one display. The part of its frame beyond that edge can belong to
        // an unrelated application, even when our panel is ordered correctly.
        self.stacking_target.is_none()
            || !self.separate_spaces
            || self.panels.len() == 1
            || self
                .target_panel
                .is_some_and(|id| self.panels[index].window_id == Some(id))
    }

    fn awaiting_order_in(&self) -> bool {
        self.presence != PanelPresence::OnScreen && !self.waiting_for_target()
    }

    fn waiting_for_target(&self) -> bool {
        self.stacking_target.is_some()
            && self.presence == PanelPresence::OrderedOut
            && self.stacking_checked.is_some()
    }

    fn release_replaced_surfaces(&mut self) {
        if !self.panels_replaced {
            self.retired.clear();
        }
    }

    fn acquires_frames_off_thread(&self) -> bool {
        // `CAMetalLayer nextDrawable` blocks for about a second when the
        // window server stops compositing a panel before AppKit reports it
        // occluded, as when an opaque cover appears (issue #36).
        true
    }

    fn prepare_surface(&mut self, _index: usize, _width: u32, _height: u32, _render_scale: f32) {}

    fn finish_frame(&mut self, presented: bool) -> Result<()> {
        match self.presence.finish_frame(self.frame_visible, presented) {
            FrameEnd::Keep => {}
            FrameEnd::OrderOut => self.order_out(),
            FrameEnd::OrderOutAndReplace => {
                self.order_out();
                self.rebuild_panels();
            }
        }
        Ok(())
    }

    fn excluded_from_capture(&self) -> bool {
        self.capture_excluded
    }

    fn fail_closed(&mut self) {
        self.order_out();
    }

    fn begin_capture_barrier(&mut self) {}

    /// The hidden frame's `finish_frame` ordered the panels out. A capture
    /// reads the window server's window list, so the barrier holds once that
    /// list no longer has the panels on screen. AppKit commits window
    /// ordering to the window server when the run loop turns, so the wait
    /// runs the run loop instead of sleeping.
    fn wait_for_capture_barrier(&mut self) -> Result<()> {
        let window_ids: Vec<_> = self
            .panels
            .iter()
            .chain(&self.retired)
            .filter_map(|entry| entry.window_id)
            .collect();
        let deadline = Instant::now() + BARRIER_TIMEOUT;
        loop {
            run_loop::run_main_loop_for(BARRIER_POLL_INTERVAL);
            // An unavailable window list confirms nothing, so it keeps
            // waiting and the bound reports the failure.
            if display::windows_on_screen(&window_ids) == Some(0) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!(
                    "capture barrier timed out waiting for the overlay panels to leave the screen"
                );
            }
        }
    }

    fn clear_capture_barrier(&mut self) {}

    fn system_cursor(&self) -> &SystemCursorAdapter {
        &self.system_cursor
    }

    fn system_cursor_mut(&mut self) -> &mut SystemCursorAdapter {
        &mut self.system_cursor
    }

    fn start_pointer_tracking(&mut self, _bounds: Option<PointerTrackingBounds>) {}

    fn pointer_tracking(&self) -> PointerTrackingInfo<'_> {
        PointerTrackingInfo {
            backend: AgentCursorPointerTrackingBackendKind::None,
            exact: false,
            reason: Some(POINTER_TRACKING_REASON),
        }
    }

    fn latest_pointer_position(&mut self) -> Option<SystemPointerPosition> {
        None
    }

    fn wait(&mut self, duration: Duration) {
        run_loop::run_main_loop_for(duration);
        self.dispatch_app_events();
    }
}

/// Capture exclusion is on where it is proven to work, unless the
/// development switch turns it off.
fn capture_exclusion_enabled(switch: Option<&str>, macos_major_version: isize) -> bool {
    let switched_off = matches!(
        switch
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "off" | "never" | "false" | "0"
    );
    !switched_off && macos_major_version >= CAPTURE_EXCLUSION_VERIFIED_FROM_MACOS
}

fn create_panels(mtm: MainThreadMarker, capture_excluded: bool) -> Result<Vec<OverlayPanel>> {
    let screens = display::screens(mtm).context("an attached screen has no display identifier")?;
    if screens.is_empty() {
        bail!("no screen is attached");
    }
    screens
        .iter()
        .map(|screen| create_panel(mtm, screen, capture_excluded))
        .collect()
}

fn create_panel(
    mtm: MainThreadMarker,
    screen: &ScreenInfo,
    capture_excluded: bool,
) -> Result<OverlayPanel> {
    let style = NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel;
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        screen.frame,
        style,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: the panel is owned by a `Retained` and must not release itself
    // when closed.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(NSScreenSaverWindowLevel);
    panel.setOpaque(false);
    panel.setBackgroundColor(Some(&NSColor::clearColor()));
    panel.setHasShadow(false);
    panel.setIgnoresMouseEvents(true);
    // Deliberate: a non-shareable window is left out of screen captures, so
    // a capture never contains the overlay and the service does not have to
    // blink it off around every observation. The cost, accepted on purpose,
    // is that the overlay is also absent from the user's own screenshots,
    // recordings, and screen sharing. See "Capture exclusion" in
    // docs/features/agent-cursor-overlay.md. `CAPTURE_EXCLUSION_ENV` turns it
    // off for visual debugging.
    if capture_excluded {
        panel.setSharingType(NSWindowSharingType::None);
    }
    // A panel hides when its application is inactive by default; this
    // application is never active.
    panel.setHidesOnDeactivate(false);
    panel.setCanHide(false);
    panel.setAnimationBehavior(NSWindowAnimationBehavior::None);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    // The initializer may place a borderless panel relative to the main
    // screen; pin it to its own screen's frame.
    panel.setFrame_display(screen.frame, false);
    let view = panel
        .contentView()
        .context("overlay panel has no content view")?;
    let (width, height) = screen
        .geometry
        .logical_size
        .context("screen has no logical size")?;
    Ok(OverlayPanel {
        display_id: screen.display_id,
        window_id: u32::try_from(panel.windowNumber()).ok(),
        panel,
        view,
        geometry: screen.geometry,
        width: u32::try_from(width).unwrap_or(1).max(1),
        height: u32::try_from(height).unwrap_or(1).max(1),
    })
}

/// Checks whether the current CoreGraphics login session reports the screen as locked.
fn session_screen_is_locked() -> bool {
    let Some(dict) = CGSessionCopyCurrentDictionary() else {
        return false;
    };
    let key = objc2_core_foundation::CFString::from_static_str("CGSSessionScreenIsLocked");
    // SAFETY: `CGSessionCopyCurrentDictionary` returns a CFDictionary keyed by CFString.
    let dict: objc2_core_foundation::CFRetained<
        objc2_core_foundation::CFDictionary<
            objc2_core_foundation::CFString,
            objc2_core_foundation::CFType,
        >,
    > = unsafe { objc2_core_foundation::CFRetained::cast_unchecked(dict) };
    let Some(value) = dict.get(&key) else {
        return false;
    };
    match value.downcast::<objc2_core_foundation::CFBoolean>() {
        Ok(locked) => locked.value(),
        Err(value) => value
            .downcast::<objc2_core_foundation::CFNumber>()
            .ok()
            .and_then(|number| number.as_i64())
            .is_some_and(|v| v != 0),
    }
}

/// Marks `changed` whenever a display is attached, detached, rearranged, or
/// changes mode. The notification is delivered on the main thread, where the
/// flag is read.
fn observe_screen_changes(
    changed: Rc<Cell<bool>>,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |_notification: NonNull<NSNotification>| {
        changed.set(true);
    });
    // SAFETY: the notification name is the AppKit constant, and the block
    // takes the notification argument the center passes.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &block,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::capture_exclusion_enabled;

    #[test]
    fn capture_exclusion_is_on_unless_the_development_switch_turns_it_off() {
        for value in [None, Some(""), Some("on"), Some("auto"), Some("anything")] {
            assert!(capture_exclusion_enabled(value, 27), "{value:?}");
        }
        for value in ["off", " OFF ", "never", "false", "0"] {
            assert!(!capture_exclusion_enabled(Some(value), 27), "{value:?}");
        }
    }

    #[test]
    fn capture_exclusion_is_claimed_only_on_macos_versions_where_it_is_proven() {
        assert!(capture_exclusion_enabled(None, 27));
        assert!(capture_exclusion_enabled(None, 28));
        // Unverified, and reported not to exclude on some of these.
        assert!(!capture_exclusion_enabled(None, 26));
        assert!(!capture_exclusion_enabled(None, 15));
    }
}
