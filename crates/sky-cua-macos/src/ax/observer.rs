//! One pull-driven run-loop source on the process's AX lane. Callbacks only
//! retain the changed object. No AX IPC, locks or tree work in the callback.
use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::time::Instant;

use objc2_application_services::{AXError, AXObserver, AXUIElement};
use objc2_core_foundation::{CFDictionary, CFRetained, CFRunLoop, CFRunLoopRunResult, CFString};

use super::element::{AxElement, cf_string};

const NOTIFICATIONS: &[&str] = &[
    "AXValueChanged",
    "AXSelectedTextChanged",
    "AXSelectedChildrenChanged",
    "AXSelectedRowsChanged",
    "AXFocusedUIElementChanged",
    "AXFocusedWindowChanged",
    "AXUIElementDestroyed",
    "AXCreated",
    "AXLayoutChanged",
    "AXRowCountChanged",
    "AXWindowCreated",
    "AXWindowMoved",
    "AXWindowResized",
    "AXSheetCreated",
    "AXTitleChanged",
    "AXWindowMiniaturized",
    "AXWindowDeminiaturized",
];
const MAX_DIRTY: usize = 32;

#[derive(Default)]
pub(super) struct Pending {
    pub targets: Vec<AxElement>,
    pub destroyed: Vec<AxElement>,
    pub rescan: bool,
    pub lost: bool,
    pub since: Option<Instant>,
}

impl Pending {
    fn push(&mut self, element: AxElement, name: &str) {
        self.since.get_or_insert_with(Instant::now);
        let list = match name {
            "AXValueChanged" | "AXSelectedTextChanged" => &mut self.targets,
            "AXTitleChanged" | "AXSelectedChildrenChanged" | "AXSelectedRowsChanged" => {
                self.rescan = true;
                &mut self.targets
            }
            "AXUIElementDestroyed" => {
                self.rescan = true;
                &mut self.destroyed
            }
            _ => {
                self.rescan = true;
                return;
            }
        };
        if !list.contains(&element) {
            if list.len() == MAX_DIRTY {
                self.lost = true;
            } else {
                list.push(element);
            }
        }
    }
}

unsafe extern "C-unwind" fn changed(
    _: NonNull<AXObserver>,
    element: NonNull<AXUIElement>,
    name: NonNull<CFString>,
    _: NonNull<CFDictionary>,
    data: *mut c_void,
) {
    // SAFETY: data points into the stable allocation owned by Observer until
    // after its source is unscheduled. This lane alone services that source.
    let pending = unsafe { &*data.cast::<RefCell<Pending>>() };
    // SAFETY: both callback arguments are borrowed for this invocation.
    let element = AxElement::from_retained(unsafe { CFRetained::retain(element) });
    let name = unsafe { name.as_ref() };
    pending.borrow_mut().push(element, &name.to_string());
}

pub(super) struct Observer {
    observer: CFRetained<AXObserver>,
    app: AxElement,
    run_loop: CFRetained<CFRunLoop>,
    mode: CFRetained<CFString>,
    registered: Vec<&'static str>,
    pending: Box<RefCell<Pending>>,
}

impl Observer {
    pub fn start(pid: i32, app: &AxElement, deadline: Instant) -> Option<Self> {
        Self::subscribe(pid, app, deadline, NOTIFICATIONS)
    }

    pub fn subscribe(
        pid: i32,
        app: &AxElement,
        deadline: Instant,
        names: &[&'static str],
    ) -> Option<Self> {
        let run_loop = CFRunLoop::current()?;
        let mut raw = ptr::null_mut();
        // SAFETY: valid callback and out pointer. The create rule gives us +1.
        let result = unsafe {
            AXObserver::create_with_info_callback(pid, Some(changed), NonNull::from(&mut raw))
        };
        if result != AXError::Success {
            return None;
        }
        let observer = unsafe { CFRetained::from_raw(NonNull::new(raw)?) };
        let mut this = Self {
            observer,
            app: app.clone(),
            run_loop,
            mode: cf_string("sky-cua.ax.changes"),
            registered: Vec::new(),
            pending: Box::default(),
        };
        let data = ptr::from_ref(&*this.pending).cast_mut().cast();
        for &name in names {
            if Instant::now() >= deadline {
                break;
            }
            // SAFETY: application and refcon both outlive the subscription.
            let status = unsafe {
                this.observer
                    .add_notification(app.native(), &cf_string(name), data)
            };
            if status == AXError::Success {
                this.registered.push(name);
            }
        }
        // SAFETY: the observer remains live until removal, on this lane.
        let source = unsafe { this.observer.run_loop_source() };
        this.run_loop.add_source(Some(&source), Some(&this.mode));
        Some(this)
    }

    pub fn unsupported(observer: Option<&Self>) -> Vec<&'static str> {
        NOTIFICATIONS
            .iter()
            .copied()
            .filter(|n| !observer.is_some_and(|o| o.registered.contains(n)))
            .collect()
    }

    pub fn wait(&self, duration: std::time::Duration) {
        CFRunLoop::run_in_mode(Some(&self.mode), duration.as_secs_f64(), true);
    }

    pub fn pump(&self) {
        for _ in 0..128 {
            if CFRunLoop::run_in_mode(Some(&self.mode), 0.0, true)
                != CFRunLoopRunResult::HandledSource
            {
                return;
            }
        }
        self.pending.borrow_mut().lost = true;
    }

    pub fn take(&self) -> Pending {
        self.pump();
        self.pending.take()
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        // SAFETY: same observer, lane, mode and registrations as in start.
        unsafe {
            self.run_loop
                .remove_source(Some(&self.observer.run_loop_source()), Some(&self.mode));
            for name in &self.registered {
                self.observer
                    .remove_notification(self.app.native(), &cf_string(name));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bursts_coalesce_and_overflow_requires_resync() {
        let mut pending = Pending::default();
        for _ in 0..300 {
            pending.push(AxElement::application(123), "AXValueChanged");
        }
        assert_eq!(pending.targets.len(), 1);
        assert!(!pending.lost);
        pending.push(AxElement::application(123), "AXUIElementDestroyed");
        assert_eq!(pending.destroyed, vec![AxElement::application(123)]);
        assert!(pending.rescan);
        for pid in 1..=MAX_DIRTY {
            pending.push(AxElement::application(pid as i32), "AXValueChanged");
        }
        assert!(pending.lost);
        assert_eq!(pending.targets.len(), MAX_DIRTY);
    }
}
