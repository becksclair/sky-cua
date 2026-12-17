//! Geometry, windows, input, permissions and action state shared by the macOS
//! Accessibility runtime (`sky-cua-ax`) and the desktop backend
//! (`sky-cua-macos`).
//!
//! Pure modules (`compact_context`, `coords`, `keymap`, `types`,
//! `window_match`) build on every target so their unit tests run in any
//! workspace gate. Everything that touches macOS frameworks is gated on
//! `target_os = "macos"`. Nothing here reads an Accessibility element.

pub mod compact_context;
pub mod coords;
pub mod display_topology;
pub mod keymap;
pub mod types;
pub mod window_match;

#[cfg(target_os = "macos")]
pub mod clock;
#[cfg(target_os = "macos")]
pub mod displays;
#[cfg(target_os = "macos")]
pub mod effects;
#[cfg(target_os = "macos")]
pub mod input;
#[cfg(target_os = "macos")]
pub mod permissions;
#[cfg(target_os = "macos")]
pub mod request;
#[cfg(target_os = "macos")]
pub mod turn;
#[cfg(target_os = "macos")]
pub mod windows;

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
