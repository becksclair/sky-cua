//! Native macOS desktop backend for the shared Computer Use contract.
//!
//! Pure modules (`coords`, `keymap`, `types`, `window_match`) build on every
//! target so their unit tests run in any workspace gate; everything that
//! touches macOS frameworks is gated on `target_os = "macos"`.

pub mod compact_context;
pub mod coords;
pub mod keymap;
pub mod power_assertions;
#[cfg(any(test, target_os = "macos"))]
pub mod takeover;
pub mod types;
pub mod window_match;

#[cfg(target_os = "macos")]
mod app_launch;
#[cfg(target_os = "macos")]
mod ax;
#[cfg(target_os = "macos")]
mod backend;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod console;
#[cfg(target_os = "macos")]
mod displays;
#[cfg(target_os = "macos")]
mod input;
#[cfg(target_os = "macos")]
mod permissions;
#[cfg(target_os = "macos")]
mod windows;

#[cfg(target_os = "macos")]
pub use backend::MacosDesktopBackend;
#[cfg(target_os = "macos")]
pub use capture::preview;
#[cfg(target_os = "macos")]
pub use input::layout::with_keyboard_layout;

/// Bundle identifier and executable of the app macOS would use for a
/// loopback HTTP page. This only queries Launch Services and opens no URL.
#[cfg(target_os = "macos")]
pub fn default_http_browser() -> Option<(String, std::path::PathBuf)> {
    use objc2::rc::autoreleasepool;
    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSBundle, NSString, NSURL};

    autoreleasepool(|_| {
        let url = NSURL::URLWithString(&NSString::from_str("http://127.0.0.1/"))?;
        let app = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url)?;
        let bundle = NSBundle::bundleWithURL(&app)?;
        Some((
            bundle.bundleIdentifier()?.to_string(),
            bundle.executableURL()?.to_file_path()?,
        ))
    })
}

#[cfg(target_os = "macos")]
pub use ax::compact as compact_accessibility;
#[cfg(target_os = "macos")]
pub use ax::revision as accessibility;
