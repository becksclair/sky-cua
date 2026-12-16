//! The advisory lock that keeps one daemon per Unix socket path.

/// Try to take the exclusive daemon lock next to the socket path.
///
/// Returns `Ok(None)` when another live daemon holds the lock. The lock file
/// is intentionally never removed: unlinking it would let a third daemon
/// acquire a fresh lock on the recreated path while the old lock holder still
/// runs, which is the stomping bug this guard exists to prevent.
pub fn acquire_singleton_lock(
    socket_path: &std::path::Path,
) -> std::io::Result<Option<std::fs::File>> {
    use std::io::Write;
    use std::os::unix::io::AsRawFd;

    let mut lock_name = socket_path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("service.sock"));
    lock_name.push(".lock");
    let lock_path = socket_path.with_file_name(lock_name);
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    match nonblocking_flock_outcome(|| {
        let result = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })? {
        FlockOutcome::Acquired => {
            lock_file.set_len(0)?;
            (&lock_file).write_all(std::process::id().to_string().as_bytes())?;
            Ok(Some(lock_file))
        }
        FlockOutcome::Held => Ok(None),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum FlockOutcome {
    Acquired,
    Held,
}

/// Drive a non-blocking flock attempt to a terminal outcome, retrying EINTR:
/// a signal can interrupt even `LOCK_NB`, and that must not abort daemon
/// startup.
fn nonblocking_flock_outcome(
    mut attempt: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<FlockOutcome> {
    loop {
        match attempt() {
            Ok(()) => return Ok(FlockOutcome::Acquired),
            Err(error) => match error.raw_os_error() {
                Some(libc::EWOULDBLOCK) => return Ok(FlockOutcome::Held),
                Some(libc::EINTR) => continue,
                _ => return Err(error),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flock_retries_eintr_until_a_terminal_outcome() {
        let mut results = vec![
            Err(std::io::Error::from_raw_os_error(libc::EINTR)),
            Err(std::io::Error::from_raw_os_error(libc::EINTR)),
            Ok(()),
        ]
        .into_iter();
        let outcome = nonblocking_flock_outcome(|| results.next().expect("attempt"))
            .expect("retry loop should reach the Ok attempt");
        assert_eq!(outcome, FlockOutcome::Acquired);

        let mut results = vec![
            Err(std::io::Error::from_raw_os_error(libc::EINTR)),
            Err(std::io::Error::from_raw_os_error(libc::EWOULDBLOCK)),
        ]
        .into_iter();
        let outcome = nonblocking_flock_outcome(|| results.next().expect("attempt"))
            .expect("held lock is a terminal outcome");
        assert_eq!(outcome, FlockOutcome::Held);

        let mut results = vec![Err(std::io::Error::from_raw_os_error(libc::EACCES))].into_iter();
        assert!(nonblocking_flock_outcome(|| results.next().expect("attempt")).is_err());
    }

    #[test]
    fn singleton_lock_excludes_second_daemon_until_released() {
        let temp_dir =
            std::env::temp_dir().join(format!("sky-cua-singleton-test-{}", std::process::id()));
        std::fs::create_dir_all(&temp_dir).expect("create test temp dir");
        let socket_path = temp_dir.join("service.sock");

        let first = acquire_singleton_lock(&socket_path)
            .expect("first acquisition should not error")
            .expect("first acquisition should win the lock");
        let lock_path = socket_path.with_file_name("service.sock.lock");
        assert_eq!(
            std::fs::read_to_string(&lock_path)
                .expect("lock file should contain owner pid")
                .trim(),
            std::process::id().to_string()
        );
        let second =
            acquire_singleton_lock(&socket_path).expect("contended probe should not error");
        assert!(second.is_none(), "second daemon must not acquire the lock");

        drop(first);
        let third = crate::test_support::after_close(|| {
            acquire_singleton_lock(&socket_path).expect("post-release acquisition should not error")
        });

        drop(third);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
