//! Launch Services application launch for an explicitly opted-in session.
//!
//! The selector is one bundle identifier, resolved to exactly one installed
//! bundle. An instance is a process of this user whose kernel executable is
//! that bundle's own `CFBundleExecutable`; helpers inside the same bundle are
//! not instances. A single running instance is reused without contacting
//! Launch Services; more than one is refused. A cold launch asks Launch
//! Services to open the bundle without activating it, never requests a new
//! instance and never accepts a substitute application. The returned process id comes
//! from Launch Services and must pass the same instance check before it is
//! reported.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
use objc2_core_foundation::{CFBundle, CFURL};
use objc2_foundation::{NSError, NSString};
use sky_cua_platform::diagnostics::BackendError;
use sky_cua_platform::model::{LaunchedApplication, validate_bundle_identifier};
use sky_cua_platform::process::darwin::{process_executable_path, process_info};
use tokio::sync::oneshot;

/// How long Launch Services may take to report the launched process.
const LAUNCH_REPORT_TIMEOUT: Duration = Duration::from_secs(15);
/// `NSUserCancelledError` in `NSCocoaErrorDomain`.
const NS_USER_CANCELLED_ERROR: isize = 3072;
/// `userCanceledErr` in `NSOSStatusErrorDomain`.
const USER_CANCELED_ERR: isize = -128;

pub(crate) async fn launch_installed_application(
    bundle_id: &str,
) -> Result<LaunchedApplication, BackendError> {
    validate_bundle_identifier(bundle_id).map_err(|message| error("InvalidRequest", message))?;
    let bundle = resolve_unique_bundle(bundle_id)?;
    let executable = bundle_executable(&bundle, bundle_id)?;

    let running = running_instances(&executable);
    match running.as_slice() {
        [] => {}
        [pid] => {
            return Ok(LaunchedApplication {
                pid: *pid,
                reused_running_instance: true,
            });
        }
        pids => {
            return Err(error(
                "ApplicationAmbiguous",
                format!(
                    "{bundle_id} has {} running instances (pids {pids:?}); refusing to pick one",
                    pids.len()
                ),
            ));
        }
    }

    let receiver = start_open(&bundle)?;
    let pid = match tokio::time::timeout(LAUNCH_REPORT_TIMEOUT, receiver).await {
        Ok(Ok(result)) => result?,
        Ok(Err(_)) => {
            return Err(error(
                "LaunchFailed",
                format!("Launch Services dropped the launch of {bundle_id} without a result"),
            ));
        }
        Err(_) => {
            return Err(error(
                "LaunchTimedOut",
                format!(
                    "Launch Services did not report a process for {bundle_id} within {} s; \
                     the launch was not retried. Inspect list_apps before asking again",
                    LAUNCH_REPORT_TIMEOUT.as_secs()
                ),
            ));
        }
    };
    verify_process_identity(pid, bundle_id, &executable)?;
    Ok(LaunchedApplication {
        pid,
        reused_running_instance: false,
    })
}

/// The one installed bundle Launch Services registers for `bundle_id`.
fn resolve_unique_bundle(bundle_id: &str) -> Result<PathBuf, BackendError> {
    let mut paths = autoreleasepool(|_| {
        NSWorkspace::sharedWorkspace()
            .URLsForApplicationsWithBundleIdentifier(&NSString::from_str(bundle_id))
            .iter()
            .filter_map(|url| url.to_file_path())
            .map(|path| path.canonicalize().unwrap_or(path))
            .filter(|path| path.is_dir())
            .collect::<Vec<_>>()
    });
    paths.sort();
    paths.dedup();
    match paths.len() {
        0 => Err(error(
            "ApplicationNotFound",
            format!("no installed application is registered for {bundle_id}"),
        )),
        1 => Ok(paths.remove(0)),
        count => Err(error(
            "ApplicationAmbiguous",
            format!(
                "{count} installed applications are registered for {bundle_id} ({}); remove the \
                 extra copies or choose a unique bundle identifier",
                paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )),
    }
}

/// The canonical main executable of `bundle`, after confirming the bundle on
/// disk still carries the requested identifier.
fn bundle_executable(bundle: &Path, bundle_id: &str) -> Result<PathBuf, BackendError> {
    let (identifier, executable) = autoreleasepool(|_| {
        let bundle =
            CFURL::from_directory_path(bundle).and_then(|url| CFBundle::new(None, Some(&url)));
        let Some(bundle) = bundle else {
            return (None, None);
        };
        (
            bundle.identifier().map(|identifier| identifier.to_string()),
            bundle.executable_url().and_then(|url| url.to_file_path()),
        )
    });
    if !identifier.is_some_and(|identifier| identifier.eq_ignore_ascii_case(bundle_id)) {
        return Err(error(
            "ApplicationNotFound",
            format!(
                "{} no longer declares {bundle_id}; refresh Launch Services and retry",
                bundle.display()
            ),
        ));
    }
    executable
        .and_then(|path| path.canonicalize().ok())
        .ok_or_else(|| {
            error(
                "LaunchFailed",
                format!("{} has no runnable main executable", bundle.display()),
            )
        })
}

/// Whether `pid` is an instance: a process of this user running `executable`.
fn is_instance(pid: u32, executable: &Path) -> bool {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    process_info(pid).is_some_and(|info| info.uid == uid)
        && process_executable_path(pid)
            .and_then(|path| path.canonicalize().ok())
            .is_some_and(|path| path == executable)
}

/// Running instances of `executable`, read from the kernel process table
/// rather than AppKit's run-loop-refreshed list.
fn running_instances(executable: &Path) -> Vec<u32> {
    let mut pids = all_pids()
        .into_iter()
        .filter_map(|pid| u32::try_from(pid).ok())
        .filter(|&pid| is_instance(pid, executable))
        .collect::<Vec<_>>();
    pids.sort_unstable();
    pids
}

fn all_pids() -> Vec<i32> {
    // SAFETY: a null buffer asks only for the current process count.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    let mut pids = vec![0_i32; count + 64];
    let Ok(bytes) = i32::try_from(pids.len() * std::mem::size_of::<i32>()) else {
        return Vec::new();
    };
    // SAFETY: `pids` is writable for `bytes` bytes.
    let written = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    pids.truncate(usize::try_from(written).unwrap_or(0));
    pids.retain(|&pid| pid > 0);
    pids
}

/// Starts the Launch Services open and returns the channel its completion
/// handler answers on. No Objective-C object is held across an await.
fn start_open(bundle: &Path) -> Result<oneshot::Receiver<Result<u32, BackendError>>, BackendError> {
    let (sender, receiver) = oneshot::channel();
    let sender = Mutex::new(Some(sender));
    autoreleasepool(|_| {
        let url = objc2_foundation::NSURL::from_directory_path(bundle).ok_or_else(|| {
            error(
                "LaunchFailed",
                format!("{} is not a valid bundle URL", bundle.display()),
            )
        })?;
        let configuration = NSWorkspaceOpenConfiguration::configuration();
        configuration.setActivates(false);
        configuration.setAddsToRecentItems(false);
        configuration.setCreatesNewApplicationInstance(false);
        configuration.setAllowsRunningApplicationSubstitution(false);
        let block = RcBlock::new(
            move |application: *mut NSRunningApplication, ns_error: *mut NSError| {
                // SAFETY: both pointers are valid for the duration of the block.
                let result = match unsafe { application.as_ref() } {
                    Some(application) => u32::try_from(application.processIdentifier())
                        .ok()
                        .filter(|&pid| pid > 0)
                        .ok_or_else(|| {
                            error(
                                "LaunchFailed",
                                "Launch Services returned an application without a process id",
                            )
                        }),
                    None => Err(launch_error(unsafe { ns_error.as_ref() })),
                };
                if let Some(sender) = sender.lock().ok().and_then(|mut slot| slot.take()) {
                    let _ = sender.send(result);
                }
            },
        );
        NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(
            &url,
            &configuration,
            Some(&block),
        );
        Ok(())
    })?;
    Ok(receiver)
}

fn launch_error(ns_error: Option<&NSError>) -> BackendError {
    let Some(ns_error) = ns_error else {
        return error(
            "LaunchFailed",
            "Launch Services reported no application and no error",
        );
    };
    let description = ns_error.localizedDescription().to_string();
    let domain = ns_error.domain().to_string();
    let code = ns_error.code();
    if matches!(
        (domain.as_str(), code),
        ("NSCocoaErrorDomain", NS_USER_CANCELLED_ERROR)
            | ("NSOSStatusErrorDomain", USER_CANCELED_ERR)
    ) {
        return error(
            "LaunchCancelled",
            format!("Launch Services reported a cancelled launch: {description}"),
        );
    }
    error(
        "LaunchFailed",
        format!(
            "Launch Services could not launch the application ({domain} {code}): {description}"
        ),
    )
}

/// The kernel must agree that `pid` is an instance of the resolved bundle, so
/// a helper, a substitute or a recycled pid is never reported as the app.
fn verify_process_identity(
    pid: u32,
    bundle_id: &str,
    executable: &Path,
) -> Result<(), BackendError> {
    if is_instance(pid, executable) {
        return Ok(());
    }
    let actual = process_executable_path(pid);
    Err(error(
        "LaunchIdentityMismatch",
        format!(
            "Launch Services reported pid {pid} for {bundle_id}, but that process runs {} \
             rather than {}; the launch result was not trusted",
            actual
                .as_deref()
                .map_or("an unknown executable".into(), |path| path
                    .display()
                    .to_string()),
            executable.display()
        ),
    ))
}

fn error(code: &'static str, message: impl Into<String>) -> BackendError {
    BackendError {
        code,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Child, Command};

    use super::*;

    #[test]
    fn launch_cancellation_requires_the_matching_error_domain() {
        let cocoa = NSString::from_str("NSCocoaErrorDomain");
        let os_status = NSString::from_str("NSOSStatusErrorDomain");
        let other = NSString::from_str("org.sky-cua.test.launch");
        for cancelled in [NSError::new(3072, &cocoa), NSError::new(-128, &os_status)] {
            assert_eq!(launch_error(Some(&cancelled)).code, "LaunchCancelled");
        }
        for failure in [
            NSError::new(3072, &other),
            NSError::new(-128, &cocoa),
            NSError::new(1, &cocoa),
        ] {
            assert_eq!(launch_error(Some(&failure)).code, "LaunchFailed");
        }
        assert_eq!(launch_error(None).code, "LaunchFailed");
    }

    /// A disposable bundle whose main executable and sibling helper are both
    /// copies of this ad hoc signed test binary (a copied platform binary such
    /// as `/bin/sleep` is killed by code signing).
    fn sibling_bundle(root: &Path, bundle_id: &str) -> PathBuf {
        let bundle = root.join("Siblings.app");
        let macos = bundle.join("Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        for name in ["Main", "Helper"] {
            std::fs::copy(std::env::current_exe().unwrap(), macos.join(name)).unwrap();
        }
        std::fs::write(
            bundle.join("Contents/Info.plist"),
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>{bundle_id}</string>
<key>CFBundleExecutable</key><string>Main</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>"#
            ),
        )
        .unwrap();
        bundle
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("sky-cua-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Running(Child);

    impl Running {
        /// Spawns `executable` and waits until the kernel reports it, so no
        /// assertion runs against a process that has not finished `exec`.
        fn start(executable: &Path) -> Self {
            let running = Self(
                Command::new(executable)
                    .args(["--exact", "app_launch::tests::idle_child", "--ignored"])
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            let expected = executable.canonicalize().unwrap();
            for _ in 0..200 {
                if process_executable_path(running.pid()).and_then(|path| path.canonicalize().ok())
                    == Some(expected.clone())
                {
                    return running;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("{} never reported its executable", executable.display());
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Keeps a spawned copy of this binary alive; a no-op when run directly.
    #[test]
    #[ignore = "process body for a_sibling_helper_is_never_an_instance"]
    fn idle_child() {
        let exe = std::env::current_exe().unwrap();
        if exe.ends_with("Main") || exe.ends_with("Helper") {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    #[test]
    fn a_sibling_helper_is_never_an_instance() {
        let root = TempDir::new("siblings");
        let bundle_id = format!("org.sky-cua.test.siblings{}", std::process::id());
        let bundle = sibling_bundle(root.path(), &bundle_id);
        let executable = bundle_executable(&bundle, &bundle_id).unwrap();
        assert_eq!(executable.file_name().unwrap(), "Main");

        let helper = Running::start(&bundle.join("Contents/MacOS/Helper"));
        assert!(running_instances(&executable).is_empty());
        assert!(
            process_executable_path(helper.pid()).is_some(),
            "helper exited early"
        );
        let mismatch = verify_process_identity(helper.pid(), &bundle_id, &executable).unwrap_err();
        assert_eq!(mismatch.code, "LaunchIdentityMismatch");

        let main = Running::start(&executable);
        assert_eq!(running_instances(&executable), vec![main.pid()]);
        verify_process_identity(main.pid(), &bundle_id, &executable).unwrap();
        assert!(
            process_executable_path(helper.pid()).is_some(),
            "helper exited early"
        );
    }

    #[test]
    fn a_bundle_that_no_longer_declares_the_identifier_is_refused() {
        let root = TempDir::new("renamed");
        let bundle = sibling_bundle(root.path(), "org.sky-cua.test.renamed");
        let refused = bundle_executable(&bundle, "org.sky-cua.test.original").unwrap_err();
        assert_eq!(refused.code, "ApplicationNotFound");
    }
}
