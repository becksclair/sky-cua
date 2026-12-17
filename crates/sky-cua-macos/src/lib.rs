//! Native macOS desktop backend for the shared Computer Use contract.
//!
//! Geometry, window, input and permission code lives in `sky-cua-macos-core`, and
//! the Accessibility runtime in `sky-cua-ax`. Everything here that touches
//! macOS frameworks is gated on `target_os = "macos"`.

pub mod power_assertions;
#[cfg(any(test, target_os = "macos"))]
pub mod takeover;

#[cfg(target_os = "macos")]
mod app_launch;
#[cfg(target_os = "macos")]
mod backend;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod console;

#[cfg(target_os = "macos")]
use sky_cua_ax as ax;
pub use sky_cua_macos_core::{
    compact_context, coords, display_topology, keymap, types, window_match,
};
#[cfg(target_os = "macos")]
use sky_cua_macos_core::{displays, input, permissions, windows};

#[cfg(target_os = "macos")]
pub use backend::MacosDesktopBackend;
#[cfg(target_os = "macos")]
pub use capture::preview;
#[cfg(target_os = "macos")]
pub use input::layout::with_keyboard_layout;

#[cfg(target_os = "macos")]
pub use ax::compact as compact_accessibility;
#[cfg(target_os = "macos")]
pub use ax::revision as accessibility;
