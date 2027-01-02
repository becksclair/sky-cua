pub(crate) mod actions;
pub(crate) mod app_match;
pub mod app_policy;
pub mod apps;
pub mod atspi;
pub mod backend;
pub(crate) mod capture_plan;
pub mod coords;
pub mod cosmic_helper;
pub(crate) mod display_power;
pub(crate) mod displays;
pub mod doctor;
pub mod env_probe;
pub mod focus;
pub(crate) mod installed_app;
pub mod kwin;
pub mod kwin_script;
pub mod portal;
pub mod session_env;
pub mod session_presence;
pub mod setup;
#[cfg(test)]
mod test_dir;
pub mod virtual_input;
pub mod windowing;
pub mod x11;

pub use backend::LinuxDesktopBackend;
