//! Narrow, strictly additive contract types for guided pointing and persistent
//! overlay annotations without blocking input (issue #180).
//!
//! Guidance marks are feedback-only visual overlays. They are kept strictly
//! separate from ordinary action click pulses (`AgentOverlayGestureEvent`) and
//! never grant input authority or imply that an action executed.

use serde::{Deserialize, Serialize};

use super::Point2;

/// Independent optional capability name for guided annotations.
pub const MAC_GUIDANCE_V1: &str = "mac.guidance.v1";

/// Maximum active guidance marks held by the overlay host at once.
pub const GUIDANCE_MAX_MARKS: usize = 32;
/// Maximum byte length of a raw label or pending-decision action hint.
pub const GUIDANCE_MAX_TEXT_BYTES: usize = 160;
/// Maximum Unicode scalar value count for a label or hint after sanitization.
pub const GUIDANCE_MAX_TEXT_CHARS: usize = 120;
/// Maximum point count for a short `ink_stroke` polyline.
pub const GUIDANCE_MAX_STROKE_POINTS: usize = 32;
/// Maximum estimated byte budget across all active marks in the guidance store.
pub const GUIDANCE_MAX_TOTAL_MEMORY_BYTES: usize = 64 * 1024;
/// Default mark lifetime when `ttl_ms` is omitted.
pub const GUIDANCE_DEFAULT_TTL_MS: u64 = 15_000;
/// Minimum allowed mark lifetime.
pub const GUIDANCE_MIN_TTL_MS: u64 = 100;
/// Maximum allowed lifetime for durable guidance marks.
pub const GUIDANCE_MAX_TTL_MS: u64 = 60_000;
/// Maximum allowed lifetime for pending-decision target marks.
pub const GUIDANCE_MAX_PENDING_DECISION_TTL_MS: u64 = 30_000;
/// Maximum guidance mutations accepted per session within a 1-second window.
pub const GUIDANCE_MAX_UPDATES_PER_SEC: u32 = 30;
/// Maximum cumulative paint-cost units rendered in a single frame.
pub const GUIDANCE_MAX_PAINT_COST_UNITS: u32 = 256;
/// Maximum byte length for scoped identifiers (`session_id`, `mark_id`, etc.).
pub const GUIDANCE_MAX_ID_BYTES: usize = 96;

/// Structural marker proving a guidance mark carries no execution authority.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceAuthority {
    /// Pure teaching / pointing guidance with no execution grant.
    #[default]
    GuideOnly,
    /// Visual target indicator while an approval or policy decision is pending.
    /// Feedback only; never input and never evidence that an action ran.
    PendingDecisionFeedbackOnly,
}

/// Tag identifying a typed guidance mark kind.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceMarkKindTag {
    Point,
    Halo,
    Rectangle,
    Arrow,
    Label,
    InkStroke,
    PendingDecision,
}

impl GuidanceMarkKindTag {
    pub const ALL: [Self; 7] = [
        Self::Point,
        Self::Halo,
        Self::Rectangle,
        Self::Arrow,
        Self::Label,
        Self::InkStroke,
        Self::PendingDecision,
    ];
}

/// Visual palette tone for guidance marks. Distinct from agent-pink action pulses.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceTone {
    /// Cool cyan/blue guide tone for pointing and teaching.
    #[default]
    Guide,
    /// Secondary indigo/violet emphasis tone.
    Emphasis,
    /// High-contrast amber/gold tone reserved for pending-decision target marks.
    PendingDecision,
}

/// Axis-aligned rectangle in the mark's anchor coordinate units.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct GuidanceRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl GuidanceRect {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
    }

    #[must_use]
    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    #[must_use]
    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    #[must_use]
    pub fn center(&self) -> Point2 {
        Point2 {
            x: self.x + self.width * 0.5,
            y: self.y + self.height * 0.5,
        }
    }
}

/// Coordinate unit for pixel-region or explicit coordinate anchors.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceCoordinateUnit {
    DesktopLogicalPoints,
    OutputLocalPoints,
    TargetRelativeNormalized,
    TargetRelativeLogicalPoints,
    PixelRegion,
}

/// Explicit linear transform from pixel-only region coordinates to desktop-logical points.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuidancePixelTransform {
    pub origin_x: f64,
    pub origin_y: f64,
    /// Desktop-logical points per source pixel along X (must be finite and > 0).
    pub scale_x: f64,
    /// Desktop-logical points per source pixel along Y (must be finite and > 0).
    pub scale_y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapping_id: Option<String>,
}

impl GuidancePixelTransform {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.origin_x.is_finite()
            && self.origin_y.is_finite()
            && self.scale_x.is_finite()
            && self.scale_y.is_finite()
            && self.scale_x > 0.0
            && self.scale_y > 0.0
            && self
                .mapping_id
                .as_ref()
                .is_none_or(|id| !id.trim().is_empty() && id.len() <= GUIDANCE_MAX_ID_BYTES)
    }

    #[must_use]
    pub fn to_desktop_logical(&self, point: Point2) -> Option<Point2> {
        if !self.is_valid() || !point.x.is_finite() || !point.y.is_finite() {
            return None;
        }
        let x = self.origin_x + point.x * self.scale_x;
        let y = self.origin_y + point.y * self.scale_y;
        (x.is_finite() && y.is_finite()).then_some(Point2 { x, y })
    }

    #[must_use]
    pub fn rect_to_desktop_logical(&self, rect: GuidanceRect) -> Option<GuidanceRect> {
        if !self.is_valid() || !rect.is_valid() {
            return None;
        }
        let origin = self.to_desktop_logical(Point2 {
            x: rect.x,
            y: rect.y,
        })?;
        let mapped = GuidanceRect {
            x: origin.x,
            y: origin.y,
            width: rect.width * self.scale_x,
            height: rect.height * self.scale_y,
        };
        mapped.is_valid().then_some(mapped)
    }
}

/// How a mark's geometry is anchored to a target or screen region.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GuidanceAnchor {
    /// Preferred mode: coordinates are relative to the proved live bounds of the
    /// target control/window. When `normalized` is true, coordinates are in
    /// `[0.0, 1.0]` fractions of target width/height; otherwise logical points
    /// offset from the target's top-left corner.
    TargetRelative {
        #[serde(default)]
        normalized: bool,
    },
    /// Pixel-only region with explicit coordinate units and linear transform.
    PixelRegion {
        unit: GuidanceCoordinateUnit,
        transform: GuidancePixelTransform,
    },
    /// Explicit global desktop-logical points (top-left origin).
    DesktopLogical,
    /// Output-local logical points relative to `scope.screen_id`.
    OutputLocal,
}

/// Target identity bound to a guidance mark for presentation-time validation.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuidanceTargetRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
}

/// Ownership and presentation scope for a guidance mark:
/// `(session_id, generation, target, screen)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuidanceScope {
    pub session_id: String,
    pub generation: u64,
    #[serde(default)]
    pub target: GuidanceTargetRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_id: Option<String>,
}

/// Bounded typed geometry for a single guidance mark.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuidanceMarkGeometry {
    Point {
        position: Point2,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius_px: Option<f32>,
    },
    Halo {
        center: Point2,
        radius_px: f32,
    },
    Rectangle {
        bounds: GuidanceRect,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        corner_radius_px: Option<f32>,
    },
    Arrow {
        from: Point2,
        to: Point2,
    },
    Label {
        position: Point2,
        text: String,
    },
    InkStroke {
        points: Vec<Point2>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width_px: Option<f32>,
    },
    /// Show the target while an approval or policy decision is pending.
    /// Feedback only: never input and never evidence that the action ran.
    PendingDecision {
        bounds: GuidanceRect,
        decision_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action_hint: Option<String>,
    },
}

impl GuidanceMarkGeometry {
    #[must_use]
    pub fn kind_tag(&self) -> GuidanceMarkKindTag {
        match self {
            Self::Point { .. } => GuidanceMarkKindTag::Point,
            Self::Halo { .. } => GuidanceMarkKindTag::Halo,
            Self::Rectangle { .. } => GuidanceMarkKindTag::Rectangle,
            Self::Arrow { .. } => GuidanceMarkKindTag::Arrow,
            Self::Label { .. } => GuidanceMarkKindTag::Label,
            Self::InkStroke { .. } => GuidanceMarkKindTag::InkStroke,
            Self::PendingDecision { .. } => GuidanceMarkKindTag::PendingDecision,
        }
    }

    /// Deterministic per-frame paint cost unit estimate for bounded rendering.
    #[must_use]
    pub fn paint_cost_units(&self) -> u32 {
        match self {
            Self::Point { .. } => 4,
            Self::Halo { .. } => 6,
            Self::Rectangle { .. } => 6,
            Self::Arrow { .. } => 8,
            Self::Label { text, .. } => 10 + (text.chars().count() as u32 / 12),
            Self::InkStroke { points, .. } => 4 + (points.len() as u32 / 2),
            Self::PendingDecision { action_hint, .. } => {
                8 + action_hint
                    .as_ref()
                    .map_or(0, |hint| 4 + (hint.chars().count() as u32 / 12))
            }
        }
    }
}

/// Complete specification for creating or replacing a scoped guidance mark.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuidanceMarkSpec {
    pub id: String,
    pub scope: GuidanceScope,
    pub anchor: GuidanceAnchor,
    pub geometry: GuidanceMarkGeometry,
    #[serde(default)]
    pub tone: GuidanceTone,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reduced_motion: Option<bool>,
    /// When true (the fail-closed default), hide this mark automatically if the
    /// host cannot prove #132 pixel-level capture exclusion on the current OS.
    /// Set to `false` only when the caller coordinates an explicit capture barrier.
    #[serde(default = "default_true")]
    pub require_capture_exclusion: bool,
    #[serde(default)]
    pub authority: GuidanceAuthority,
}

/// Proved live geometry and ownership state for a target window/control.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GuidanceTargetObservation {
    pub window_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<GuidanceRect>,
    pub on_active_space: bool,
    #[serde(default)]
    pub ambiguous: bool,
    #[serde(default = "default_true")]
    pub has_reliable_transform: bool,
}

fn default_true() -> bool {
    true
}

/// Outcome that ends a pending-decision mark.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PendingDecisionOutcome {
    Approved,
    Refused,
    Stopped,
    Superseded,
    TargetStale,
}

/// Structured reason a guidance mark was cleared, hidden, or invalidated.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceClearReason {
    #[default]
    ExplicitClear,
    Expired,
    Refused,
    Stopped,
    Superseded,
    TargetStale,
    TargetDisappeared,
    TargetMovedWithoutTransform,
    TargetAmbiguous,
    OwnerChanged,
    InactiveSpace,
    ScreenLocked,
    PermissionLost,
    Disconnected,
    CaptureExclusionUnsupported,
    CaptureBarrierHidden,
    SessionMismatch,
}

/// Scope or environment invalidation event routed to the guidance store.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuidanceInvalidationEvent {
    TargetMovedWithoutTransform {
        window_id: String,
    },
    TargetDisappeared {
        window_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control_id: Option<String>,
    },
    TargetOwnerChanged {
        window_id: String,
        new_owner_pid: u32,
    },
    TargetAmbiguous {
        window_id: String,
    },
    SpaceBecameInactive {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        screen_id: Option<String>,
    },
    ScreenLocked,
    ScreenUnlocked,
    PermissionLost,
    SessionStopped {
        session_id: String,
    },
    SessionDisconnected {
        session_id: String,
    },
    GenerationSuperseded {
        session_id: String,
        new_generation: u64,
    },
    DecisionResolved {
        session_id: String,
        decision_id: String,
        outcome: PendingDecisionOutcome,
    },
}

/// Narrow guidance command surface sent over the overlay-host protocol.
/// Contains zero input, click, focus, or execution operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum GuidanceCommand {
    UpsertMark {
        mark: Box<GuidanceMarkSpec>,
    },
    RemoveMark {
        session_id: String,
        generation: u64,
        mark_id: String,
        #[serde(default)]
        reason: GuidanceClearReason,
    },
    ClearSession {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
        #[serde(default)]
        reason: GuidanceClearReason,
    },
    ClearAll {
        #[serde(default)]
        reason: GuidanceClearReason,
    },
    Invalidate {
        event: GuidanceInvalidationEvent,
    },
    UpdateTarget {
        observation: GuidanceTargetObservation,
    },
    SetReducedMotion {
        enabled: bool,
    },
    Status,
}

/// Structured guidance capability block attached additively to `AgentCursorCapabilities`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuidanceCapabilities {
    pub supported: bool,
    pub guide_only_no_input: bool,
    pub capture_exclusion_proven: bool,
    pub safe_capture_barrier: bool,
    pub reduced_motion: bool,
    pub max_marks: u32,
    pub max_text_bytes: u32,
    pub max_stroke_points: u32,
    pub max_memory_bytes: u32,
    pub max_ttl_ms: u64,
    pub max_updates_per_sec: u32,
    pub max_paint_cost_units: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_mark_kinds: Vec<GuidanceMarkKindTag>,
}

/// Summary of one active mark returned in `GuidanceStatus`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuidanceMarkSummary {
    pub id: String,
    pub session_id: String,
    pub generation: u64,
    pub kind: GuidanceMarkKindTag,
    pub authority: GuidanceAuthority,
    pub visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_reason: Option<GuidanceClearReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_paint_us: Option<u64>,
    pub expires_at_ms: u64,
}

/// Cumulative counters for guidance operations, rejections, and invalidations.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuidanceCounters {
    pub created: u64,
    pub replaced: u64,
    pub expired: u64,
    pub cleared: u64,
    pub invalidated: u64,
    pub rejected_foreign_session: u64,
    pub rejected_stale_generation: u64,
    pub rejected_bounds: u64,
    pub rejected_rate_limit: u64,
    pub hidden_on_capture_fallback: u64,
}

/// Structured guidance state snapshot returned on `OverlayHostReply`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GuidanceStatus {
    pub active_mark_count: u32,
    pub pending_decision_count: u32,
    pub visible_mark_count: u32,
    pub hidden_mark_count: u32,
    pub paint_cost_units: u32,
    pub memory_bytes: u32,
    pub reduced_motion: bool,
    pub capture_hidden: bool,
    pub screen_locked: bool,
    pub permission_lost: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_first_paint_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_pending_decision_first_paint_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_clear_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<GuidanceMarkSummary>,
    pub counters: GuidanceCounters,
    /// Store revision after this reply's command. Bumps on every visual change.
    #[serde(default)]
    pub revision: u64,
    /// Latest store revision a frame was presented for. A change is on screen
    /// (or cleared from it) once `presented_revision >= revision`.
    #[serde(default)]
    pub presented_revision: u64,
}

/// Sanitizes label or hint text so it is strictly inert single-line plain text.
///
/// Rejects raw inputs exceeding [`GUIDANCE_MAX_TEXT_BYTES`], strips ANSI CSI
/// escapes, ASCII/C1 control characters, and Unicode bidi override/isolate
/// format characters, collapses whitespace to single ASCII spaces, and enforces
/// [`GUIDANCE_MAX_TEXT_CHARS`].
pub fn sanitize_inert_label_text(raw: &str) -> Result<String, &'static str> {
    if raw.len() > GUIDANCE_MAX_TEXT_BYTES {
        return Err("label text exceeds maximum byte length");
    }
    let mut out = String::with_capacity(raw.len().min(GUIDANCE_MAX_TEXT_BYTES));
    let mut chars = raw.chars().peekable();
    let mut last_was_space = true;

    while let Some(ch) = chars.next() {
        // Strip ANSI escape sequences (ESC [ ... final byte).
        if ch == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                let _ = chars.next();
                for esc in chars.by_ref() {
                    if ('@'..='~').contains(&esc) {
                        break;
                    }
                }
            }
            continue;
        }
        if is_disallowed_control_or_bidi(ch) {
            continue;
        }
        if ch.is_whitespace() {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
            continue;
        }
        out.push(ch);
        last_was_space = false;
    }

    let trimmed = out.trim().to_string();
    if trimmed.is_empty() {
        return Err("label text must contain visible inert characters");
    }
    if trimmed.chars().count() > GUIDANCE_MAX_TEXT_CHARS {
        return Err("label text exceeds maximum character length");
    }
    Ok(trimmed)
}

fn is_disallowed_control_or_bidi(ch: char) -> bool {
    let code = ch as u32;
    let is_control = ch.is_control() && !matches!(ch, '\t' | '\n' | '\r');
    let is_bidi_format = matches!(
        code,
        0x061C | 0x200E | 0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFEFF
    );
    is_control || is_bidi_format
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_inert_label_strips_controls_ansi_and_bidi() {
        let dirty = "  \x1b[31mClick\x1b[0m \u{202E}Save\u{202C}\x00\nNow\t!  ";
        let clean = sanitize_inert_label_text(dirty).expect("clean text");
        assert_eq!(clean, "Click Save Now !");

        // HTML/markup stays literal inert text (never interpreted, never dropped).
        let literal = sanitize_inert_label_text("<b>Press OK</b>").expect("literal");
        assert_eq!(literal, "<b>Press OK</b>");

        // Excess length or empty-after-stripping is rejected.
        assert!(
            sanitize_inert_label_text("a".repeat(GUIDANCE_MAX_TEXT_BYTES + 1).as_str()).is_err()
        );
        assert!(sanitize_inert_label_text("\x00\x1b[31m   \u{202E}").is_err());
    }

    #[test]
    fn pixel_transform_rejects_non_positive_or_non_finite_scale() {
        let good = GuidancePixelTransform {
            origin_x: 100.0,
            origin_y: 50.0,
            scale_x: 0.5,
            scale_y: 0.5,
            mapping_id: Some("map-1".to_string()),
        };
        assert_eq!(
            good.to_desktop_logical(Point2 { x: 20.0, y: 40.0 }),
            Some(Point2 { x: 110.0, y: 70.0 })
        );

        let zero_scale = GuidancePixelTransform {
            scale_x: 0.0,
            ..good.clone()
        };
        assert!(
            zero_scale
                .to_desktop_logical(Point2 { x: 1.0, y: 1.0 })
                .is_none()
        );

        let nan_origin = GuidancePixelTransform {
            origin_x: f64::NAN,
            ..good
        };
        assert!(
            nan_origin
                .to_desktop_logical(Point2 { x: 1.0, y: 1.0 })
                .is_none()
        );
    }

    #[test]
    fn guidance_command_round_trips_as_snake_case_json() {
        let cmd = GuidanceCommand::UpsertMark {
            mark: Box::new(GuidanceMarkSpec {
                id: "pending-1".to_string(),
                scope: GuidanceScope {
                    session_id: "sess-a".to_string(),
                    generation: 3,
                    target: GuidanceTargetRef {
                        window_id: Some("42".to_string()),
                        control_id: Some("btn-save".to_string()),
                        target_revision: Some(7),
                        owner_pid: Some(1234),
                    },
                    screen_id: Some("1".to_string()),
                },
                anchor: GuidanceAnchor::TargetRelative { normalized: true },
                geometry: GuidanceMarkGeometry::PendingDecision {
                    bounds: GuidanceRect {
                        x: 0.0,
                        y: 0.0,
                        width: 1.0,
                        height: 1.0,
                    },
                    decision_id: "dec-9".to_string(),
                    action_hint: Some("Approve Send".to_string()),
                },
                tone: GuidanceTone::PendingDecision,
                ttl_ms: Some(10_000),
                reduced_motion: Some(false),
                require_capture_exclusion: false,
                authority: GuidanceAuthority::PendingDecisionFeedbackOnly,
            }),
        };

        let json = serde_json::to_value(&cmd).expect("serialize");
        assert_eq!(json["op"], "upsert_mark");
        assert_eq!(json["mark"]["geometry"]["kind"], "pending_decision");
        assert_eq!(json["mark"]["authority"], "pending_decision_feedback_only");

        let decoded: GuidanceCommand = serde_json::from_value(json).expect("deserialize");
        assert_eq!(decoded, cmd);
    }
}
