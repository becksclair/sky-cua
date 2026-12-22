//! Fixtures shared by the workspace's unit tests, which may all run as threads
//! of one process. The `test-support` feature only adds items, because Cargo
//! can also enable it for a binary built in the same invocation.

use std::path::PathBuf;

/// Base directory for test Unix-socket fixtures.
///
/// Linux keeps the process temp directory. On macOS `$TMPDIR` is a per-user
/// directory about 50 bytes deep, which leaves too little of the 104-byte
/// `sun_path` for the fixtures' descriptive directory and socket names, so
/// those fixtures live under `/tmp` instead.
pub fn socket_temp_root() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    }
}

/// Create a directory no other test uses. Two threads can read the same clock
/// value, so a counter tells them apart.
pub fn unique_temp_dir(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = socket_temp_root().join(format!("sky-cua-{name}-{}-{sequence}", std::process::id()));
    // An aborted run whose pid was reused may have left this path behind.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

/// Retry `attempt` until closing a lock or listener has taken effect. A child
/// that another test thread is spawning keeps a copy of every open descriptor
/// until it execs, which can delay that.
#[cfg(unix)]
pub fn after_close<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(result) = attempt() {
            return result;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "closing had no effect"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Wait until a child writes to its piped stdout. Copies of a test binary do that
/// at the start.
///
/// The kernel knows a new program by name while macOS still reads its file to
/// approve the launch. Deleting the file at that time can crash `syspolicyd`, and
/// then every launch that it was approving hangs, in any program on the Mac.
#[cfg(unix)]
pub fn wait_until_running(child: &mut std::process::Child) {
    use std::io::Read;

    let stdout = child.stdout.as_mut().expect("the child's stdout is piped");
    stdout.read_exact(&mut [0]).expect("the child runs");
}

/// Write an executable script that this process never holds open for writing.
///
/// A child forked by another test thread briefly inherits every open
/// descriptor, and Linux refuses to execute a file that any process has open
/// for writing. Copying from a separate process avoids that race.
#[cfg(unix)]
pub fn write_executable(path: &std::path::Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    let source = path.with_extension("source");
    std::fs::write(&source, script).expect("write script source");
    std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o700))
        .expect("make script executable");
    let status = std::process::Command::new("cp")
        .arg(&source)
        .arg(path)
        .status()
        .expect("run cp");
    std::fs::remove_file(source).expect("remove script source");
    assert!(status.success(), "copy the script to {}", path.display());
}
