//! Native macOS notification watcher for display, Space, lock, and app
//! lifetime changes.
//!
//! Notifications only signal that something changed; callers always
//! re-enumerate CoreGraphics display descriptors, console lock state, TCC
//! consent, and window state after receiving a signal.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc as std_mpsc};
use std::thread::{self, JoinHandle};

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{
    NSApplicationDidChangeScreenParametersNotification, NSWorkspace,
    NSWorkspaceActiveSpaceDidChangeNotification, NSWorkspaceDidHideApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification, NSWorkspaceDidUnhideApplicationNotification,
    NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidSleepNotification,
    NSWorkspaceScreensDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
};
use objc2_core_foundation::{
    CFBoolean, CFPreferencesCopyAppValue, CFRetained, CFRunLoop, CFRunLoopRunResult, CFString,
    kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayChangeSummaryFlags, CGDisplayRegisterReconfigurationCallback,
    CGDisplayRemoveReconfigurationCallback, CGError, CGMainDisplayID,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSString,
};
use sky_cua_macos_core::display_topology::{SpaceState, TopologySnapshot};
use tokio::sync::mpsc;

use crate::{displays, permissions};

/// Coarse category of a native display, Space, session, or app notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemNotification {
    /// CoreGraphics display reconfiguration began (`BeginConfigurationFlag`).
    DisplayReconfigurationBegin { display_id: u32, flags: u32 },
    /// CoreGraphics display reconfiguration completed.
    DisplayReconfigured { display_id: u32, flags: u32 },
    /// AppKit `NSApplicationDidChangeScreenParametersNotification`.
    ScreenParametersChanged,
    /// Workspace `NSWorkspaceActiveSpaceDidChangeNotification`.
    ActiveSpaceChanged,
    /// Session resigned active, screen slept, system slept, or screen locked.
    SessionLockedOrSlept,
    /// Session became active, screen woke, system woke, or screen unlocked.
    SessionUnlockedOrWoke,
    /// Application terminated, hid, or unhid.
    ApplicationLifecycleChanged,
}

/// Tracks TCC consent changes monotonically so revoking and re-granting a
/// permission never restores an older consent generation.
#[derive(Debug)]
pub struct ConsentTracker {
    state: Mutex<(Option<permissions::PermissionStatus>, u64)>,
}

impl Default for ConsentTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsentTracker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Mutex::new((None, 1)),
        }
    }

    /// Samples current TCC grants and advances the generation if any grant
    /// changed since the previous sample.
    pub fn sample_live(&self) -> (permissions::PermissionStatus, u64) {
        let grants = permissions::status();
        let generation = self.observe(grants);
        (grants, generation)
    }

    /// Deterministic state update used by both live sampling and tests.
    pub fn observe(&self, grants: permissions::PermissionStatus) -> u64 {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match guard.0 {
            Some(prev) if prev == grants => guard.1,
            Some(_) => {
                guard.0 = Some(grants);
                guard.1 += 1;
                guard.1
            }
            None => {
                guard.0 = Some(grants);
                guard.1
            }
        }
    }
}

/// Thread-safe query for the macOS "Displays have separate Spaces" preference.
/// macOS sets `spans-displays = true` only when separate Spaces are disabled.
#[must_use]
pub fn separate_spaces_enabled() -> bool {
    let key = CFString::from_str("spans-displays");
    let app = CFString::from_str("com.apple.spaces");
    let spans = CFPreferencesCopyAppValue(&key, &app)
        .and_then(|value| value.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool))
        .unwrap_or(false);
    !spans
}

/// Re-enumerates CoreGraphics displays, Space generation, lock state, and
/// consent generation into a fresh `TopologySnapshot`.
#[must_use]
pub fn enumerate_live_topology(space_generation: u64, consent_generation: u64) -> TopologySnapshot {
    TopologySnapshot {
        displays: displays::enumerate_display_descriptors(),
        space: SpaceState {
            space_generation,
            separate_spaces: separate_spaces_enabled(),
            active_space_by_display: BTreeMap::new(),
        },
        session_locked: !crate::console::ready(),
        consent_generation,
    }
}

struct CallbackSink {
    tx: mpsc::Sender<SystemNotification>,
    space_generation: Arc<AtomicU64>,
}

impl CallbackSink {
    fn emit(&self, event: SystemNotification) {
        if matches!(event, SystemNotification::ActiveSpaceChanged) {
            self.space_generation.fetch_add(1, Ordering::AcqRel);
        }
        // Coalesce when full: every notification only triggers a fresh
        // re-enumeration, so dropping duplicate signals never drops state.
        let _ = self.tx.try_send(event);
    }
}

unsafe extern "C-unwind" fn cg_reconfiguration_callback(
    display: CGDirectDisplayID,
    flags: CGDisplayChangeSummaryFlags,
    user_info: *mut c_void,
) {
    if user_info.is_null() {
        return;
    }
    // SAFETY: `user_info` points to an `Arc<CallbackSink>` clone kept alive
    // until `CGDisplayRemoveReconfigurationCallback` finishes on teardown.
    let sink = unsafe { &*user_info.cast::<CallbackSink>() };
    let event = if flags.contains(CGDisplayChangeSummaryFlags::BeginConfigurationFlag) {
        SystemNotification::DisplayReconfigurationBegin {
            display_id: display,
            flags: flags.0,
        }
    } else {
        SystemNotification::DisplayReconfigured {
            display_id: display,
            flags: flags.0,
        }
    };
    sink.emit(event);
}

/// Dedicated run-loop watcher for CoreGraphics, AppKit, Workspace, and
/// distributed screen-lock notifications. Dropping it removes all callbacks
/// and stops the watcher thread cleanly.
pub struct SystemChangeWatcher {
    stop: Arc<AtomicBool>,
    run_loop: Arc<Mutex<Option<SendRunLoop>>>,
    space_generation: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

struct SendRunLoop(CFRetained<CFRunLoop>);

// SAFETY: `CFRunLoop::stop` / `CFRunLoop::wake_up` are documented thread-safe.
unsafe impl Send for SendRunLoop {}

impl SystemChangeWatcher {
    /// Starts listening for CoreGraphics display reconfigurations, AppKit
    /// screen parameter changes, Workspace Space/sleep/session/app lifecycle
    /// changes, and screen lock/unlock notifications.
    pub fn start() -> Result<(Self, mpsc::Receiver<SystemNotification>), String> {
        let (tx, rx) = mpsc::channel(64);
        let stop = Arc::new(AtomicBool::new(false));
        let run_loop = Arc::new(Mutex::new(None));
        let space_generation = Arc::new(AtomicU64::new(1));
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<(), String>>(1);

        let thread_stop = Arc::clone(&stop);
        let thread_loop = Arc::clone(&run_loop);
        let thread_space = Arc::clone(&space_generation);
        let handle = thread::Builder::new()
            .name("sky-cua-display-watcher".into())
            .spawn(move || {
                autoreleasepool(|_| {
                    run_watcher(tx, thread_stop, thread_loop, thread_space, ready_tx);
                });
            })
            .map_err(|err| format!("failed to spawn display watcher thread: {err}"))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok((
                Self {
                    stop,
                    run_loop,
                    space_generation,
                    thread: Some(handle),
                },
                rx,
            )),
            Ok(Err(message)) => {
                let _ = handle.join();
                Err(message)
            }
            Err(_) => {
                let _ = handle.join();
                Err("display watcher exited before becoming ready".into())
            }
        }
    }

    /// Monotonic Space change generation observed by this watcher.
    #[must_use]
    pub fn space_generation(&self) -> u64 {
        self.space_generation.load(Ordering::Acquire)
    }

    /// Re-enumerates live CoreGraphics displays, Space generation, lock state,
    /// and TCC consent generation after receiving any notification. Never
    /// trusts the notification payload alone.
    #[must_use]
    pub fn reenumerate_after_notification(
        &self,
        _notification: SystemNotification,
        consent: &ConsentTracker,
    ) -> TopologySnapshot {
        let (_, consent_generation) = consent.sample_live();
        enumerate_live_topology(self.space_generation(), consent_generation)
    }
}

impl Drop for SystemChangeWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(rl) = self
            .run_loop
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            rl.0.stop();
            rl.0.wake_up();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn run_watcher(
    tx: mpsc::Sender<SystemNotification>,
    stop: Arc<AtomicBool>,
    run_loop_slot: Arc<Mutex<Option<SendRunLoop>>>,
    space_generation: Arc<AtomicU64>,
    ready: std_mpsc::SyncSender<Result<(), String>>,
) {
    let Some(current_loop) = CFRunLoop::current() else {
        let _ = ready.send(Err("CFRunLoop::current returned None".into()));
        return;
    };
    *run_loop_slot.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(SendRunLoop(current_loop.clone()));

    // Ensure the CoreGraphics window-server connection exists before
    // registering a reconfiguration callback.
    let _ = CGMainDisplayID();

    let sink = Arc::new(CallbackSink {
        tx,
        space_generation,
    });
    let cg_user_info = Arc::into_raw(Arc::clone(&sink)).cast_mut().cast::<c_void>();
    // SAFETY: `cg_user_info` stays valid until `CGDisplayRemoveReconfigurationCallback`
    // completes below before `Arc::from_raw` reclaims it.
    let cg_registered = unsafe {
        CGDisplayRegisterReconfigurationCallback(Some(cg_reconfiguration_callback), cg_user_info)
    } == CGError::Success;

    let app_center = NSNotificationCenter::defaultCenter();
    let ws_center = NSWorkspace::sharedWorkspace().notificationCenter();
    let dist_center = NSDistributedNotificationCenter::defaultCenter();

    let make_block = |event: SystemNotification| {
        let sink = Arc::clone(&sink);
        RcBlock::new(move |_: NonNull<NSNotification>| sink.emit(event))
    };

    let screen_block = make_block(SystemNotification::ScreenParametersChanged);
    let space_block = make_block(SystemNotification::ActiveSpaceChanged);
    let lock_block = make_block(SystemNotification::SessionLockedOrSlept);
    let wake_block = make_block(SystemNotification::SessionUnlockedOrWoke);
    let app_block = make_block(SystemNotification::ApplicationLifecycleChanged);

    // SAFETY: notification names are Apple SDK constants; blocks own Arc<CallbackSink>
    // and all tokens are removed from their respective notification centers below.
    let app_observer = unsafe {
        app_center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &screen_block,
        )
    };
    let ws_observers = unsafe {
        [
            (NSWorkspaceActiveSpaceDidChangeNotification, &space_block),
            (NSWorkspaceSessionDidResignActiveNotification, &lock_block),
            (NSWorkspaceScreensDidSleepNotification, &lock_block),
            (NSWorkspaceWillSleepNotification, &lock_block),
            (NSWorkspaceSessionDidBecomeActiveNotification, &wake_block),
            (NSWorkspaceScreensDidWakeNotification, &wake_block),
            (NSWorkspaceDidWakeNotification, &wake_block),
            (NSWorkspaceDidTerminateApplicationNotification, &app_block),
            (NSWorkspaceDidHideApplicationNotification, &app_block),
            (NSWorkspaceDidUnhideApplicationNotification, &app_block),
        ]
        .map(|(name, block)| {
            ws_center.addObserverForName_object_queue_usingBlock(Some(name), None, None, block)
        })
    };
    let screen_locked_name = NSString::from_str("com.apple.screenIsLocked");
    let screen_unlocked_name = NSString::from_str("com.apple.screenIsUnlocked");
    let dist_observers = unsafe {
        [
            (&*screen_locked_name, &lock_block),
            (&*screen_unlocked_name, &wake_block),
        ]
        .map(|(name, block)| {
            dist_center.addObserverForName_object_queue_usingBlock(Some(name), None, None, block)
        })
    };

    let _ = ready.send(Ok(()));

    // SAFETY: `kCFRunLoopDefaultMode` is a static CoreFoundation constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    while !stop.load(Ordering::Acquire) {
        let result = autoreleasepool(|_| CFRunLoop::run_in_mode(mode, 0.1, false));
        if matches!(result, CFRunLoopRunResult::Stopped) {
            break;
        }
    }

    if cg_registered {
        // SAFETY: removes the exact callback and pointer registered above.
        unsafe {
            CGDisplayRemoveReconfigurationCallback(Some(cg_reconfiguration_callback), cg_user_info);
        }
    }
    // SAFETY: callback is unregistered, so reclaiming the leaked Arc count is safe.
    unsafe {
        let _ = Arc::from_raw(cg_user_info.cast::<CallbackSink>());
    }
    unsafe {
        app_center.removeObserver((*app_observer).as_ref());
        for observer in ws_observers {
            ws_center.removeObserver((*observer).as_ref());
        }
        for observer in dist_observers {
            dist_center.removeObserver((*observer).as_ref());
        }
    }
    *run_loop_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_tracker_bumps_monotonically_and_never_rewinds_on_regrant() {
        let tracker = ConsentTracker::new();
        let granted = permissions::PermissionStatus {
            accessibility: true,
            screen_capture: true,
            post_event: true,
        };
        let revoked = permissions::PermissionStatus {
            screen_capture: false,
            ..granted
        };
        let g1 = tracker.observe(granted);
        assert_eq!(tracker.observe(granted), g1);
        let g2 = tracker.observe(revoked);
        assert!(g2 > g1);
        let g3 = tracker.observe(granted);
        assert!(g3 > g2);
    }

    #[test]
    fn watcher_starts_and_stops_cleanly_without_leaking_threads() {
        let (watcher, _rx) = SystemChangeWatcher::start().unwrap();
        assert_eq!(watcher.space_generation(), 1);
        drop(watcher);
    }
}
