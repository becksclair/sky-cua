//! Native macOS notification watcher for display, Space, lock, and app
//! lifetime changes.
//!
//! Notifications only signal that something changed; callers always
//! re-enumerate CoreGraphics display descriptors, console lock state, TCC
//! consent, and window state after receiving a signal.
//!
//! ## Run-loop caveat
//!
//! macOS delivers `CGDisplayRegisterReconfigurationCallback`,
//! `NSApplicationDidChangeScreenParametersNotification`, `NSWorkspace`, and
//! `NSDistributedNotificationCenter` notifications via the process's main run
//! loop (`CFRunLoopGetMain` / `NSApplication`). In a host process that pumps
//! the main run loop, observers registered here receive those notifications
//! directly. In a headless daemon without a main run loop (see `displays.rs`
//! and `console.rs`), WindowServer does not pump those notifications on a
//! background thread, so callers must also invoke [`enumerate_live_topology`]
//! synchronously on reads and ticks.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, Weak, mpsc as std_mpsc};
use std::thread::{self, JoinHandle};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSApplicationDidChangeScreenParametersNotification, NSWorkspace,
    NSWorkspaceActiveSpaceDidChangeNotification, NSWorkspaceDidHideApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification, NSWorkspaceDidUnhideApplicationNotification,
    NSWorkspaceDidWakeNotification, NSWorkspaceScreensDidSleepNotification,
    NSWorkspaceScreensDidWakeNotification, NSWorkspaceSessionDidBecomeActiveNotification,
    NSWorkspaceSessionDidResignActiveNotification, NSWorkspaceWillSleepNotification,
};
use objc2_core_foundation::{
    CFBoolean, CFPreferencesCopyAppValue, CFRetained, CFRunLoop, CFRunLoopRunResult,
    CFRunLoopSource, CFRunLoopSourceContext, CFString, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayChangeSummaryFlags, CGDisplayRegisterReconfigurationCallback,
    CGMainDisplayID,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSObjectProtocol,
    NSString,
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

/// Process-wide weak sink registry for `CGDisplayRegisterReconfigurationCallback`.
///
/// CoreGraphics invokes the reconfiguration callback on the main/CGS thread
/// without synchronizing against a background thread calling
/// `CGDisplayRemoveReconfigurationCallback`. Registering a single process-wide
/// callback with a null `user_info` pointer and fanning out through `Weak`
/// handles eliminates any raw-pointer use-after-free on watcher teardown.
static CG_CALLBACK_ONCE: Once = Once::new();
static CG_SINKS: Mutex<Vec<Weak<CallbackSink>>> = Mutex::new(Vec::new());

fn register_cg_sink(sink: &Arc<CallbackSink>) {
    {
        let mut sinks = CG_SINKS.lock().unwrap_or_else(|e| e.into_inner());
        sinks.retain(|entry| entry.strong_count() > 0);
        sinks.push(Arc::downgrade(sink));
    }
    CG_CALLBACK_ONCE.call_once(|| {
        let _ = CGMainDisplayID();
        // SAFETY: callback takes null `user_info` and reads only the static
        // `CG_SINKS` mutex, so it stays valid for the lifetime of the process.
        unsafe {
            let _ = CGDisplayRegisterReconfigurationCallback(
                Some(cg_reconfiguration_callback),
                std::ptr::null_mut(),
            );
        }
    });
}

fn prune_cg_sinks() {
    let mut sinks = CG_SINKS.lock().unwrap_or_else(|e| e.into_inner());
    sinks.retain(|entry| entry.strong_count() > 0);
}

fn dispatch_cg_reconfiguration(display: CGDirectDisplayID, flags: CGDisplayChangeSummaryFlags) {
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
    let live: Vec<Arc<CallbackSink>> = {
        let mut sinks = CG_SINKS.lock().unwrap_or_else(|e| e.into_inner());
        let mut active = Vec::with_capacity(sinks.len());
        sinks.retain(|entry| match entry.upgrade() {
            Some(sink) => {
                active.push(sink);
                true
            }
            None => false,
        });
        active
    };
    for sink in live {
        sink.emit(event);
    }
}

unsafe extern "C-unwind" fn cg_reconfiguration_callback(
    display: CGDirectDisplayID,
    flags: CGDisplayChangeSummaryFlags,
    _user_info: *mut c_void,
) {
    dispatch_cg_reconfiguration(display, flags);
}

/// Dedicated idle-sleeping watcher for CoreGraphics, AppKit, Workspace, and
/// distributed screen-lock notifications. Dropping it removes all notification
/// observers, invalidates its keepalive run-loop source, and joins its thread.
pub struct SystemChangeWatcher {
    stop: Arc<AtomicBool>,
    run_loop: Arc<Mutex<Option<SendRunLoop>>>,
    space_generation: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
    #[cfg(test)]
    thread_cpu_ns: Arc<AtomicU64>,
    #[cfg(test)]
    loop_iterations: Arc<AtomicU64>,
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
        #[cfg(test)]
        let thread_cpu_ns = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let loop_iterations = Arc::new(AtomicU64::new(0));
        #[cfg(test)]
        let worker_cpu_ns = Arc::clone(&thread_cpu_ns);
        #[cfg(test)]
        let worker_iterations = Arc::clone(&loop_iterations);
        let handle = thread::Builder::new()
            .name("sky-cua-display-watcher".into())
            .spawn(move || {
                autoreleasepool(|_| {
                    run_watcher(
                        tx,
                        thread_stop,
                        thread_loop,
                        thread_space,
                        ready_tx,
                        #[cfg(test)]
                        worker_cpu_ns,
                        #[cfg(test)]
                        worker_iterations,
                    );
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
                    #[cfg(test)]
                    thread_cpu_ns,
                    #[cfg(test)]
                    loop_iterations,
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

/// Panic-safe RAII cleanup for run-loop sources and notification observers.
struct WatcherGuard {
    run_loop: CFRetained<CFRunLoop>,
    keepalive: CFRetained<CFRunLoopSource>,
    run_loop_slot: Arc<Mutex<Option<SendRunLoop>>>,
    app_center: Retained<NSNotificationCenter>,
    app_observer: Retained<ProtocolObject<dyn NSObjectProtocol>>,
    ws_center: Retained<NSNotificationCenter>,
    ws_observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    dist_center: Retained<NSDistributedNotificationCenter>,
    dist_observers: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
    sink: Option<Arc<CallbackSink>>,
}

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        // SAFETY: `kCFRunLoopDefaultMode` is a static CoreFoundation constant
        // and every observer token was returned by the matching center.
        unsafe {
            let mode = kCFRunLoopDefaultMode;
            self.run_loop.remove_source(Some(&self.keepalive), mode);
            self.keepalive.invalidate();
            self.app_center
                .removeObserver((*self.app_observer).as_ref());
            for observer in &self.ws_observers {
                self.ws_center.removeObserver((**observer).as_ref());
            }
            for observer in &self.dist_observers {
                self.dist_center.removeObserver((**observer).as_ref());
            }
        }
        // Drop our strong reference before pruning so this watcher's Weak entry
        // is removed from `CG_SINKS`.
        drop(self.sink.take());
        prune_cg_sinks();
        *self.run_loop_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

fn create_keepalive_source() -> Option<CFRetained<CFRunLoopSource>> {
    let mut ctx = CFRunLoopSourceContext {
        version: 0,
        info: std::ptr::null_mut(),
        retain: None,
        release: None,
        copyDescription: None,
        equal: None,
        hash: None,
        schedule: None,
        cancel: None,
        perform: None,
    };
    // SAFETY: valid version-0 context with no callbacks or external pointers.
    unsafe { CFRunLoopSource::new(None, 0, &mut ctx) }
}

#[cfg(test)]
fn current_thread_cpu_ns() -> u64 {
    // SAFETY: valid timespec pointer with CLOCK_THREAD_CPUTIME_ID.
    unsafe {
        let mut ts = std::mem::zeroed::<libc::timespec>();
        if libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) == 0 {
            ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
        } else {
            0
        }
    }
}

fn run_watcher(
    tx: mpsc::Sender<SystemNotification>,
    stop: Arc<AtomicBool>,
    run_loop_slot: Arc<Mutex<Option<SendRunLoop>>>,
    space_generation: Arc<AtomicU64>,
    ready: std_mpsc::SyncSender<Result<(), String>>,
    #[cfg(test)] thread_cpu_ns: Arc<AtomicU64>,
    #[cfg(test)] loop_iterations: Arc<AtomicU64>,
) {
    let Some(current_loop) = CFRunLoop::current() else {
        let _ = ready.send(Err("CFRunLoop::current returned None".into()));
        return;
    };
    let Some(keepalive) = create_keepalive_source() else {
        let _ = ready.send(Err("CFRunLoopSource::new returned None".into()));
        return;
    };
    // SAFETY: `kCFRunLoopDefaultMode` is a static CoreFoundation constant.
    let mode = unsafe { kCFRunLoopDefaultMode };
    // Attaching a valid CFRunLoopSource prevents CFRunLoopRunInMode from
    // returning `Finished` immediately and busy-spinning at 100% CPU.
    current_loop.add_source(Some(&keepalive), mode);
    *run_loop_slot.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(SendRunLoop(current_loop.clone()));

    let sink = Arc::new(CallbackSink {
        tx,
        space_generation,
    });
    register_cg_sink(&sink);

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

    // SAFETY: notification names are Apple SDK constants; blocks own
    // `Arc<CallbackSink>` and `WatcherGuard` removes every token on drop/panic.
    let app_observer = unsafe {
        app_center.addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidChangeScreenParametersNotification),
            None,
            None,
            &screen_block,
        )
    };
    let ws_observers: Vec<_> = unsafe {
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
        .into_iter()
        .map(|(name, block)| {
            ws_center.addObserverForName_object_queue_usingBlock(Some(name), None, None, block)
        })
        .collect()
    };
    let screen_locked_name = NSString::from_str("com.apple.screenIsLocked");
    let screen_unlocked_name = NSString::from_str("com.apple.screenIsUnlocked");
    let dist_observers: Vec<_> = unsafe {
        [
            (&*screen_locked_name, &lock_block),
            (&*screen_unlocked_name, &wake_block),
        ]
        .into_iter()
        .map(|(name, block)| {
            dist_center.addObserverForName_object_queue_usingBlock(Some(name), None, None, block)
        })
        .collect()
    };

    let _guard = WatcherGuard {
        run_loop: current_loop,
        keepalive,
        run_loop_slot,
        app_center,
        app_observer,
        ws_center,
        ws_observers,
        dist_center,
        dist_observers,
        sink: Some(sink),
    };

    let _ = ready.send(Ok(()));

    #[cfg(test)]
    let cpu_start_ns = current_thread_cpu_ns();

    while !stop.load(Ordering::Acquire) {
        #[cfg(test)]
        loop_iterations.fetch_add(1, Ordering::Relaxed);
        let result = autoreleasepool(|_| CFRunLoop::run_in_mode(mode, 1.0, false));
        if matches!(
            result,
            CFRunLoopRunResult::Stopped | CFRunLoopRunResult::Finished
        ) {
            break;
        }
    }

    #[cfg(test)]
    thread_cpu_ns.store(
        current_thread_cpu_ns().saturating_sub(cpu_start_ns),
        Ordering::Release,
    );
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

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
    fn watcher_idles_without_busy_spinning() {
        let (watcher, _rx) = SystemChangeWatcher::start().unwrap();
        assert_eq!(watcher.space_generation(), 1);
        let thread_cpu_ns = Arc::clone(&watcher.thread_cpu_ns);
        let loop_iterations = Arc::clone(&watcher.loop_iterations);
        std::thread::sleep(Duration::from_millis(160));
        drop(watcher);
        let cpu_delta_ms = thread_cpu_ns.load(Ordering::Acquire) / 1_000_000;
        let iterations = loop_iterations.load(Ordering::Acquire);
        // A busy-spinning run loop burns ~160 ms of thread CPU and thousands of
        // iterations over a 160 ms sleep; an idle kernel-blocked CFRunLoopSource
        // burns < 5 ms and completes <= 2 iterations (1.0 s timeout).
        assert!(
            cpu_delta_ms < 40,
            "watcher thread busy-spun: {cpu_delta_ms} ms thread CPU over 160 ms sleep ({iterations} iterations)"
        );
        assert!(
            iterations <= 2,
            "watcher thread busy-spun: {iterations} run_in_mode iterations over 160 ms sleep"
        );
    }

    #[tokio::test]
    async fn watcher_delivers_appkit_and_cg_notifications_and_reenumerates() {
        let (watcher, mut rx) = SystemChangeWatcher::start().unwrap();
        let consent = ConsentTracker::new();

        // 1. Real AppKit NSNotificationCenter delivery.
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: posting a standard notification name with null object is safe.
        unsafe {
            center.postNotificationName_object(
                NSApplicationDidChangeScreenParametersNotification,
                None,
            );
        }
        let appkit_event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(appkit_event, SystemNotification::ScreenParametersChanged);
        let snap = watcher.reenumerate_after_notification(appkit_event, &consent);
        assert_eq!(snap.space.space_generation, 1);

        // 2. CoreGraphics reconfiguration callback dispatch via weak registry.
        dispatch_cg_reconfiguration(42, CGDisplayChangeSummaryFlags::BeginConfigurationFlag);
        let cg_begin = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            cg_begin,
            SystemNotification::DisplayReconfigurationBegin {
                display_id: 42,
                flags: CGDisplayChangeSummaryFlags::BeginConfigurationFlag.0,
            }
        );

        dispatch_cg_reconfiguration(42, CGDisplayChangeSummaryFlags::SetModeFlag);
        let cg_done = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            cg_done,
            SystemNotification::DisplayReconfigured {
                display_id: 42,
                flags: CGDisplayChangeSummaryFlags::SetModeFlag.0,
            }
        );

        // 3. Dropping the watcher prunes its sink so late CG callbacks do not
        // crash or dereference freed memory.
        drop(watcher);
        dispatch_cg_reconfiguration(42, CGDisplayChangeSummaryFlags::RemoveFlag);
    }
}
