use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// Records live assertions and can fail the next create or release per kind.
#[derive(Default)]
struct FakePowerAssertions {
    next_id: AtomicU32,
    live: Mutex<Vec<(u32, AssertionKind)>>,
    calls: Mutex<Vec<String>>,
    fail_create: Mutex<Vec<AssertionKind>>,
    fail_release: Mutex<Vec<u32>>,
}

impl FakePowerAssertions {
    fn live(&self) -> Vec<AssertionKind> {
        self.live
            .lock()
            .unwrap()
            .iter()
            .map(|(_, kind)| *kind)
            .collect()
    }

    fn creates(&self) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.starts_with("create"))
            .count()
    }
}

impl PowerAssertionProvider for FakePowerAssertions {
    fn create(&self, kind: AssertionKind, name: &str) -> Result<u32, String> {
        assert_eq!(name, ASSERTION_NAME);
        self.calls
            .lock()
            .unwrap()
            .push(format!("create {}", kind.type_name()));
        let mut fail = self.fail_create.lock().unwrap();
        if let Some(index) = fail.iter().position(|failed| *failed == kind) {
            fail.remove(index);
            return Err("kIOReturnNotPrivileged".to_string());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        self.live.lock().unwrap().push((id, kind));
        Ok(id)
    }

    fn release(&self, id: u32) -> Result<(), String> {
        self.calls.lock().unwrap().push(format!("release {id}"));
        let mut fail = self.fail_release.lock().unwrap();
        if let Some(index) = fail.iter().position(|failed| *failed == id) {
            fail.remove(index);
            return Err("kIOReturnError".to_string());
        }
        self.live.lock().unwrap().retain(|(live, _)| *live != id);
        Ok(())
    }
}

fn manager() -> (Arc<FakePowerAssertions>, PowerAssertionManager) {
    let provider = Arc::new(FakePowerAssertions::default());
    let manager = PowerAssertionManager::with_provider(provider.clone());
    (provider, manager)
}

const BOTH: SessionPresenceIntent = SessionPresenceIntent {
    unlock: false,
    inhibit_lock: true,
    inhibit_suspend: true,
};

#[test]
fn flags_map_to_independent_assertions_and_unlock_is_never_claimed() {
    let (provider, manager) = manager();

    let display_only = manager.ensure(SessionPresenceIntent {
        unlock: true,
        inhibit_lock: true,
        inhibit_suspend: false,
    });
    assert_eq!(display_only.backend, BACKEND_NAME);
    assert!(display_only.supported && !display_only.unlock_supported);
    assert_eq!(display_only.locked, None);
    assert!(display_only.lock_inhibited && !display_only.suspend_inhibited);
    assert!(display_only.detail.contains("unlock requested but skipped"));
    assert_eq!(provider.live(), vec![AssertionKind::DisplayIdle]);

    let system_only =
        PowerAssertionManager::with_provider(provider.clone()).ensure(SessionPresenceIntent {
            unlock: false,
            inhibit_lock: false,
            inhibit_suspend: true,
        });
    assert!(!system_only.lock_inhibited && system_only.suspend_inhibited);
}

#[test]
fn repeated_ensure_and_status_never_duplicate() {
    let (provider, manager) = manager();
    for _ in 0..3 {
        manager.ensure(BOTH);
        manager.status();
    }
    assert_eq!(provider.creates(), 2);
    assert_eq!(provider.live().len(), 2);
}

#[test]
fn changed_intent_adds_only_the_missing_assertion() {
    let (provider, manager) = manager();
    manager.ensure(SessionPresenceIntent {
        unlock: false,
        inhibit_lock: true,
        inhibit_suspend: false,
    });
    let widened = manager.ensure(BOTH);
    let narrowed = manager.ensure(SessionPresenceIntent {
        unlock: false,
        inhibit_lock: false,
        inhibit_suspend: true,
    });

    assert!(widened.lock_inhibited && widened.suspend_inhibited);
    assert!(narrowed.lock_inhibited, "ensure is additive until release");
    assert_eq!(provider.creates(), 2);
}

#[test]
fn partial_failure_keeps_the_success_and_retries_only_the_failure() {
    let (provider, manager) = manager();
    provider
        .fail_create
        .lock()
        .unwrap()
        .push(AssertionKind::SystemIdle);

    let partial = manager.ensure(BOTH);
    assert!(partial.lock_inhibited && !partial.suspend_inhibited);
    assert!(partial.detail.contains("PreventUserIdleSystemSleep failed"));
    let doctor = manager.doctor_report();
    assert!(doctor.inhibit_lock.ok && !doctor.inhibit_suspend.ok);
    assert!(manager.status().detail.contains("failed"));

    let retried = manager.ensure(BOTH);
    assert!(retried.lock_inhibited && retried.suspend_inhibited);
    assert_eq!(provider.creates(), 3);
    assert_eq!(provider.live().len(), 2);
    assert!(manager.doctor_report().inhibit_suspend.ok);
}

#[test]
fn release_drops_everything_and_failed_release_stays_reported() {
    let (provider, manager) = manager();
    manager.ensure(BOTH);
    let system_id = provider
        .live
        .lock()
        .unwrap()
        .iter()
        .find(|(_, kind)| *kind == AssertionKind::SystemIdle)
        .unwrap()
        .0;
    provider.fail_release.lock().unwrap().push(system_id);

    let failed = manager.release(true);
    assert!(!failed.lock_inhibited);
    assert!(
        failed.suspend_inhibited,
        "a failed release must not claim success"
    );
    assert!(failed.detail.contains("relock requested but skipped"));
    assert!(!manager.doctor_report().inhibit_suspend.ok);

    let retried = manager.release(false);
    assert!(!retried.lock_inhibited && !retried.suspend_inhibited);
    assert!(provider.live().is_empty());

    let idle = manager.release(false);
    assert!(idle.detail.contains("no power assertion was held"));
}

#[test]
fn concurrent_ensures_create_each_assertion_once() {
    let (provider, manager) = manager();
    let manager = Arc::new(manager);
    let threads = (0..16)
        .map(|_| {
            let manager = Arc::clone(&manager);
            std::thread::spawn(move || manager.ensure(BOTH))
        })
        .collect::<Vec<_>>();
    for thread in threads {
        let status = thread.join().unwrap();
        assert!(status.lock_inhibited && status.suspend_inhibited);
    }
    assert_eq!(provider.creates(), 2);
}

#[test]
fn status_and_doctor_are_read_only() {
    let (provider, manager) = manager();
    let status = manager.status();
    let doctor = manager.doctor_report();

    assert!(!status.lock_inhibited && !status.suspend_inhibited);
    assert!(provider.calls.lock().unwrap().is_empty());
    assert!(!doctor.unlock.ok && !doctor.lock_state_readable.ok);
    assert!(doctor.inhibit_lock.ok && doctor.inhibit_suspend.ok);
    assert!(doctor.inhibit_lock.detail.contains("manual lock"));
}

#[test]
fn dropping_the_manager_releases_held_assertions() {
    let (provider, manager) = manager();
    manager.ensure(BOTH);
    drop(manager);
    assert!(provider.live().is_empty());
}
