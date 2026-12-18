#[cfg(target_os = "windows")]
mod backend;
#[cfg(any(target_os = "windows", test))]
mod capture_ladder;
#[cfg(any(target_os = "windows", test))]
mod pixels;
#[cfg(target_os = "windows")]
mod session_presence;
#[cfg(target_os = "windows")]
mod uia;
#[cfg(target_os = "windows")]
mod wgc;

#[cfg(target_os = "windows")]
pub use backend::WindowsDesktopBackend;
