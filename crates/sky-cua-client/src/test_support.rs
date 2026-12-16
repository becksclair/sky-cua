//! Helpers shared by the unit tests, which all run as threads of one process.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// Wait for the effect of closing a descriptor, such as a pipe hangup or a
/// released lock. A child that another test thread is spawning keeps a copy of
/// every open descriptor until it execs, which can delay that effect.
pub(crate) fn wait_for_close(mut took_effect: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !took_effect() {
        assert!(Instant::now() < deadline, "closing had no effect");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Write an executable script that this process never holds open for writing.
///
/// A child forked by another test thread briefly inherits every open
/// descriptor, and Linux refuses to execute a file that any process has open
/// for writing. Copying from a separate process avoids that race.
pub(crate) fn write_executable(path: &Path, script: &str) {
    let source = path.with_extension("source");
    fs::write(&source, script).expect("write script source");
    fs::set_permissions(&source, fs::Permissions::from_mode(0o700)).expect("make it executable");
    let status = Command::new("cp")
        .arg(&source)
        .arg(path)
        .status()
        .expect("run cp");
    assert!(status.success(), "copy the script to {}", path.display());
}
