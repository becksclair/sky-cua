//! Guided pointing and persistent annotations state, presentation-time
//! validation, and GPU primitive layout (issue #180).
//!
//! Guidance marks are strictly separate from ordinary action click pulses
//! (`AgentOverlayGestureEvent`) and never carry input or execution authority.

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod primitives;
pub mod store;
#[cfg(test)]
mod tests;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use primitives::{
    FONT_ATLAS_HEIGHT, FONT_ATLAS_RGBA_LEN, FONT_ATLAS_WIDTH, GuidancePrimitive,
    MAX_GUIDANCE_PRIMITIVES, build_font_atlas_rgba, build_surface_primitives,
};
pub use store::{
    GuidanceApplyOutcome, GuidanceStore, PresentationEnv, ResolvedGuidanceFrame,
    ResolvedGuidanceMark, ResolvedMarkGeometry, ScreenDescriptor, TargetLiveState,
};
