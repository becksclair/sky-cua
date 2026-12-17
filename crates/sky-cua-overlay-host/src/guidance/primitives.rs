//! Bounded GPU primitive layout and inert 5x7 ASCII bitmap glyph atlas for
//! guided annotations.
//!
//! Every mark compiles into a small bounded list of axis-aligned quad
//! primitives in physical buffer pixels. The vertex shader emits tight
//! bounding quads (O(mark area), never O(fullscreen * marks)), and the
//! fragment shader evaluates crisp anti-aliased SDF shapes and inert bitmap
//! glyphs with premultiplied alpha.

use sky_cua_platform::model::{GuidanceRect, GuidanceTone, Point2};

use super::store::{ResolvedGuidanceFrame, ResolvedMarkGeometry};
use crate::surface_host::geometry::{
    OutputGeometry, box_reaches_output, translate_to_output_local,
};

/// Hard cap on GPU primitives emitted per surface per frame.
pub const MAX_GUIDANCE_PRIMITIVES: usize = 512;

/// GPU primitive kind codes shared with `GUIDANCE_SHADER`.
pub const PRIM_POINT: u32 = 1;
pub const PRIM_HALO: u32 = 2;
pub const PRIM_RECT: u32 = 3;
pub const PRIM_SEGMENT: u32 = 4;
pub const PRIM_ARROW_HEAD: u32 = 5;
pub const PRIM_PENDING_FRAME: u32 = 6;
pub const PRIM_FILLED_PILL: u32 = 7;
pub const PRIM_GLYPH: u32 = 8;

/// Embedded 5x7 ASCII font atlas dimensions (printable ASCII 0x20..=0x7E = 95 glyphs).
const FONT_FIRST_CHAR: u8 = 0x20;
const FONT_LAST_CHAR: u8 = 0x7E;
const FONT_GLYPH_COUNT: usize = (FONT_LAST_CHAR - FONT_FIRST_CHAR + 1) as usize;
const FONT_CELL_W: u32 = 6;
const FONT_CELL_H: u32 = 8;
pub const FONT_ATLAS_WIDTH: u32 = FONT_GLYPH_COUNT as u32 * FONT_CELL_W;
pub const FONT_ATLAS_HEIGHT: u32 = FONT_CELL_H;
pub const FONT_ATLAS_RGBA_LEN: usize = (FONT_ATLAS_WIDTH * FONT_ATLAS_HEIGHT * 4) as usize;

/// One instanced guidance primitive in physical buffer pixels (64 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GuidancePrimitive {
    /// Tight quad bounds `(min_x, min_y, max_x, max_y)` in physical buffer px.
    pub bounds_px: [f32; 4],
    /// Kind-specific geometry A:
    /// - Point/Halo/Rect/Pending/Pill: `(center_x, center_y, half_w, half_h)`
    /// - Segment/ArrowHead: `(p0_x, p0_y, p1_x, p1_y)`
    /// - Glyph: `(u_min, v_min, u_max, v_max)`
    pub geom_a: [f32; 4],
    /// Stroke width or half-width parameter in physical px.
    pub stroke_px: f32,
    /// Corner radius or auxiliary parameter in physical px.
    pub aux_px: f32,
    /// Translucent interior fill alpha in `0..=1`.
    pub fill_alpha: f32,
    /// Direct integer flags: `kind | (animated << 8) | (render_scale_tenths << 16)`.
    /// Stored as `u32` (never bitcast through `f32`) to avoid subnormal flush-to-zero.
    pub flags: u32,
    /// Straight sRGB color `(r, g, b, alpha)` in `0..=1`.
    pub color: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<GuidancePrimitive>() == 64);
const _: () = assert!(std::mem::align_of::<GuidancePrimitive>() == 4);
const _: () = assert!(std::mem::offset_of!(GuidancePrimitive, stroke_px) == 32);
const _: () = assert!(std::mem::offset_of!(GuidancePrimitive, aux_px) == 36);
const _: () = assert!(std::mem::offset_of!(GuidancePrimitive, fill_alpha) == 40);
const _: () = assert!(std::mem::offset_of!(GuidancePrimitive, flags) == 44);
const _: () = assert!(std::mem::offset_of!(GuidancePrimitive, color) == 48);

/// Uniform header for the guidance shader (32 bytes, 16-byte aligned).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GuidanceUniform {
    /// `(surface_width_px, surface_height_px, time_ms, render_scale)`
    pub viewport: [f32; 4],
    /// `(primitive_count, reduced_motion, 0, 0)`
    pub flags: [u32; 4],
}

const _: () = assert!(std::mem::size_of::<GuidanceUniform>() == 32);

pub fn guidance_uniform_as_bytes(value: &GuidanceUniform) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(
            std::ptr::from_ref(value).cast::<u8>(),
            std::mem::size_of::<GuidanceUniform>(),
        )
    }
}

pub fn guidance_primitives_as_bytes(values: &[GuidancePrimitive]) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), std::mem::size_of_val(values))
    }
}

pub(crate) fn pack_flags(kind: u32, animated: bool, render_scale: f32) -> u32 {
    let scale_tenths = (render_scale.clamp(1.0, 8.0) * 10.0).round() as u32;
    (kind & 0xFF) | (u32::from(animated) << 8) | ((scale_tenths & 0xFF) << 16)
}

fn tone_rgba(tone: GuidanceTone) -> [f32; 4] {
    match tone {
        // Crisp teal-cyan guide palette: clearly distinct from agent pink.
        GuidanceTone::Guide => [0.10, 0.78, 0.96, 0.96],
        // Distinct indigo/violet emphasis tone.
        GuidanceTone::Emphasis => [0.46, 0.42, 0.98, 0.95],
        // High-contrast amber/gold reserved for pending-decision target marks.
        GuidanceTone::PendingDecision => [0.98, 0.68, 0.08, 0.98],
    }
}

/// Translates a resolved desktop-logical guidance frame into bounded physical-px
/// primitives for one output surface.
#[must_use]
pub fn build_surface_primitives(
    frame: &ResolvedGuidanceFrame,
    output: Option<OutputGeometry>,
    surface_screen_id: Option<&str>,
    surface_width: u32,
    surface_height: u32,
    render_scale: f32,
) -> Vec<GuidancePrimitive> {
    let scale = render_scale.max(1.0);
    let mut out = Vec::new();
    let origin = output.map_or((0, 0), |g| g.position);
    let output_size = output
        .and_then(|g| g.logical_size)
        .unwrap_or((surface_width as i32, surface_height as i32));

    for mark in &frame.marks {
        if out.len() >= MAX_GUIDANCE_PRIMITIVES {
            break;
        }
        // Keep screen-scoped marks strictly on their scoped display (no seam spill).
        if let (Some(expected_screen), Some(actual_screen)) =
            (mark.screen_id.as_deref(), surface_screen_id)
            && expected_screen != actual_screen
        {
            continue;
        }
        let color = tone_rgba(mark.tone);
        let animated = !mark.reduced_motion;

        let to_phys = |p: Point2| -> (f32, f32) {
            let (lx, ly) = translate_to_output_local((p.x, p.y), origin);
            (lx as f32 * scale, ly as f32 * scale)
        };

        match &mark.geometry {
            ResolvedMarkGeometry::Point {
                position,
                radius_px,
            } => {
                let reach = f64::from(*radius_px) + 12.0;
                if !box_reaches_output(
                    (position.x, position.y),
                    (position.x, position.y),
                    origin,
                    output_size,
                    reach,
                ) {
                    continue;
                }
                let (cx, cy) = to_phys(*position);
                let r = *radius_px * scale;
                let pad = r + 6.0 * scale;
                out.push(GuidancePrimitive {
                    bounds_px: [cx - pad, cy - pad, cx + pad, cy + pad],
                    geom_a: [cx, cy, r, r],
                    stroke_px: 2.5 * scale,
                    aux_px: 0.0,
                    fill_alpha: 0.30,
                    flags: pack_flags(PRIM_POINT, false, scale),
                    color,
                });
            }
            ResolvedMarkGeometry::Halo { center, radius_px } => {
                let reach = f64::from(*radius_px) + 16.0;
                if !box_reaches_output(
                    (center.x, center.y),
                    (center.x, center.y),
                    origin,
                    output_size,
                    reach,
                ) {
                    continue;
                }
                let (cx, cy) = to_phys(*center);
                let r = *radius_px * scale;
                let stroke = 3.5 * scale;
                let pad = r + stroke + 10.0 * scale;
                out.push(GuidancePrimitive {
                    bounds_px: [cx - pad, cy - pad, cx + pad, cy + pad],
                    geom_a: [cx, cy, r, r],
                    stroke_px: stroke,
                    aux_px: 0.0,
                    fill_alpha: 0.14,
                    flags: pack_flags(PRIM_HALO, animated, scale),
                    color,
                });
            }
            ResolvedMarkGeometry::Rectangle {
                bounds,
                corner_radius_px,
            } => {
                if !box_reaches_output(
                    (bounds.x, bounds.y),
                    (bounds.right(), bounds.bottom()),
                    origin,
                    output_size,
                    12.0,
                ) {
                    continue;
                }
                push_rect_primitive(
                    &mut out,
                    *bounds,
                    origin,
                    scale,
                    *corner_radius_px,
                    PRIM_RECT,
                    false,
                    color,
                    0.12,
                );
            }
            ResolvedMarkGeometry::Arrow { from, to } => {
                let min = (from.x.min(to.x), from.y.min(to.y));
                let max = (from.x.max(to.x), from.y.max(to.y));
                if !box_reaches_output(min, max, origin, output_size, 24.0) {
                    continue;
                }
                let (x0, y0) = to_phys(*from);
                let (x1, y1) = to_phys(*to);
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len = (dx * dx + dy * dy).sqrt();
                if !len.is_finite() || len < 1.0 {
                    continue;
                }
                let ux = dx / len;
                let uy = dy / len;
                let head_len = (14.0 * scale).min(len * 0.45);
                let shaft_end_x = x1 - ux * head_len * 0.65;
                let shaft_end_y = y1 - uy * head_len * 0.65;
                let stroke = 3.5 * scale;
                let pad = stroke + 4.0 * scale;
                out.push(GuidancePrimitive {
                    bounds_px: [
                        x0.min(shaft_end_x) - pad,
                        y0.min(shaft_end_y) - pad,
                        x0.max(shaft_end_x) + pad,
                        y0.max(shaft_end_y) + pad,
                    ],
                    geom_a: [x0, y0, shaft_end_x, shaft_end_y],
                    stroke_px: stroke,
                    aux_px: 0.0,
                    fill_alpha: 0.0,
                    flags: pack_flags(PRIM_SEGMENT, false, scale),
                    color,
                });
                if out.len() < MAX_GUIDANCE_PRIMITIVES {
                    let base_x = x1 - ux * head_len;
                    let base_y = y1 - uy * head_len;
                    let head_pad = head_len + 4.0 * scale;
                    out.push(GuidancePrimitive {
                        bounds_px: [
                            x1.min(base_x) - head_pad,
                            y1.min(base_y) - head_pad,
                            x1.max(base_x) + head_pad,
                            y1.max(base_y) + head_pad,
                        ],
                        geom_a: [base_x, base_y, x1, y1],
                        stroke_px: head_len * 0.55,
                        aux_px: 0.0,
                        fill_alpha: 0.0,
                        flags: pack_flags(PRIM_ARROW_HEAD, false, scale),
                        color,
                    });
                }
            }
            ResolvedMarkGeometry::Label { position, text } => {
                let (px, py) = to_phys(*position);
                push_label_primitives(
                    &mut out,
                    px,
                    py,
                    text,
                    scale,
                    color,
                    [0.08, 0.11, 0.16, 0.90],
                    (surface_width as f32 * scale, surface_height as f32 * scale),
                );
            }
            ResolvedMarkGeometry::InkStroke { points, width_px } => {
                if points.len() < 2 {
                    continue;
                }
                let mut min = (f64::MAX, f64::MAX);
                let mut max = (f64::MIN, f64::MIN);
                for p in points {
                    min.0 = min.0.min(p.x);
                    min.1 = min.1.min(p.y);
                    max.0 = max.0.max(p.x);
                    max.1 = max.1.max(p.y);
                }
                let stroke = *width_px * scale;
                if !box_reaches_output(min, max, origin, output_size, f64::from(*width_px) + 8.0) {
                    continue;
                }
                let pad = stroke + 3.0 * scale;
                for pair in points.windows(2) {
                    if out.len() >= MAX_GUIDANCE_PRIMITIVES {
                        break;
                    }
                    let (x0, y0) = to_phys(pair[0]);
                    let (x1, y1) = to_phys(pair[1]);
                    out.push(GuidancePrimitive {
                        bounds_px: [
                            x0.min(x1) - pad,
                            y0.min(y1) - pad,
                            x0.max(x1) + pad,
                            y0.max(y1) + pad,
                        ],
                        geom_a: [x0, y0, x1, y1],
                        stroke_px: stroke,
                        aux_px: 0.0,
                        fill_alpha: 0.0,
                        flags: pack_flags(PRIM_SEGMENT, false, scale),
                        color,
                    });
                }
            }
            ResolvedMarkGeometry::PendingDecision {
                bounds,
                action_hint,
                ..
            } => {
                if !box_reaches_output(
                    (bounds.x, bounds.y),
                    (bounds.right(), bounds.bottom()),
                    origin,
                    output_size,
                    28.0,
                ) {
                    continue;
                }
                push_rect_primitive(
                    &mut out,
                    *bounds,
                    origin,
                    scale,
                    8.0,
                    PRIM_PENDING_FRAME,
                    animated,
                    color,
                    0.14,
                );
                if let Some(hint) = action_hint.as_deref() {
                    let (lx, ly) = translate_to_output_local((bounds.x, bounds.y - 24.0), origin);
                    push_label_primitives(
                        &mut out,
                        lx as f32 * scale,
                        (ly.max(4.0)) as f32 * scale,
                        hint,
                        scale,
                        [1.0, 0.96, 0.84, 0.98],
                        [0.22, 0.14, 0.02, 0.92],
                        (surface_width as f32 * scale, surface_height as f32 * scale),
                    );
                }
            }
        }
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn push_rect_primitive(
    out: &mut Vec<GuidancePrimitive>,
    bounds: GuidanceRect,
    origin: (i32, i32),
    scale: f32,
    corner_radius_px: f32,
    kind: u32,
    animated: bool,
    color: [f32; 4],
    fill_alpha: f32,
) {
    let (lx, ly) = translate_to_output_local((bounds.x, bounds.y), origin);
    let x = lx as f32 * scale;
    let y = ly as f32 * scale;
    let w = (bounds.width as f32 * scale).max(2.0);
    let h = (bounds.height as f32 * scale).max(2.0);
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let stroke = 3.0 * scale;
    let pad = stroke + 6.0 * scale;
    out.push(GuidancePrimitive {
        bounds_px: [x - pad, y - pad, x + w + pad, y + h + pad],
        geom_a: [cx, cy, w * 0.5, h * 0.5],
        stroke_px: stroke,
        aux_px: corner_radius_px * scale,
        fill_alpha,
        flags: pack_flags(kind, animated, scale),
        color,
    });
}

#[allow(clippy::too_many_arguments)]
fn push_label_primitives(
    out: &mut Vec<GuidancePrimitive>,
    anchor_x: f32,
    anchor_y: f32,
    text: &str,
    scale: f32,
    text_color: [f32; 4],
    bg_color: [f32; 4],
    viewport_px: (f32, f32),
) {
    if out.len() >= MAX_GUIDANCE_PRIMITIVES || text.is_empty() {
        return;
    }
    let glyph_w = 8.0 * scale;
    let glyph_h = 12.0 * scale;
    let advance = 9.0 * scale;
    let pad_x = 8.0 * scale;
    let pad_y = 5.0 * scale;
    let chars: Vec<char> = text.chars().collect();
    let box_w = chars.len() as f32 * advance + pad_x * 2.0;
    let box_h = glyph_h + pad_y * 2.0;

    // Skip labels completely outside this surface.
    if anchor_x + box_w < 0.0
        || anchor_y + box_h < 0.0
        || anchor_x > viewport_px.0
        || anchor_y > viewport_px.1
    {
        return;
    }

    let cx = anchor_x + box_w * 0.5;
    let cy = anchor_y + box_h * 0.5;
    out.push(GuidancePrimitive {
        bounds_px: [
            anchor_x - 2.0,
            anchor_y - 2.0,
            anchor_x + box_w + 2.0,
            anchor_y + box_h + 2.0,
        ],
        geom_a: [cx, cy, box_w * 0.5, box_h * 0.5],
        stroke_px: 1.5 * scale,
        aux_px: 6.0 * scale,
        fill_alpha: 1.0,
        flags: pack_flags(PRIM_FILLED_PILL, false, scale),
        color: bg_color,
    });

    for (idx, ch) in chars.into_iter().enumerate() {
        if out.len() >= MAX_GUIDANCE_PRIMITIVES {
            break;
        }
        let code = ch as u32;
        let glyph_index =
            if (u32::from(FONT_FIRST_CHAR)..=u32::from(FONT_LAST_CHAR)).contains(&code) {
                (code - u32::from(FONT_FIRST_CHAR)) as usize
            } else {
                (b'?' - FONT_FIRST_CHAR) as usize
            };
        let u0 = (glyph_index as u32 * FONT_CELL_W) as f32 / FONT_ATLAS_WIDTH as f32;
        let u1 = ((glyph_index as u32 * FONT_CELL_W) + 5) as f32 / FONT_ATLAS_WIDTH as f32;
        let gx = anchor_x + pad_x + idx as f32 * advance;
        let gy = anchor_y + pad_y;
        out.push(GuidancePrimitive {
            bounds_px: [gx, gy, gx + glyph_w, gy + glyph_h],
            geom_a: [u0, 0.0, u1, 7.0 / FONT_ATLAS_HEIGHT as f32],
            stroke_px: 0.0,
            aux_px: 0.0,
            fill_alpha: 0.0,
            flags: pack_flags(PRIM_GLYPH, false, scale),
            color: text_color,
        });
    }
}

/// Builds the embedded 5x7 ASCII bitmap font atlas as linear RGBA8 bytes
/// (alpha channel carries crisp glyph coverage). Zero OS font or text-shaping
/// surface: label strings are strictly inert bytes mapped to fixed bitmaps.
#[must_use]
pub fn build_font_atlas_rgba() -> Vec<u8> {
    let mut rgba = vec![0_u8; FONT_ATLAS_RGBA_LEN];
    for glyph_idx in 0..FONT_GLYPH_COUNT {
        let ch = FONT_FIRST_CHAR + glyph_idx as u8;
        let rows = glyph_5x7(ch);
        let x_offset = glyph_idx as u32 * FONT_CELL_W;
        for (row, &bits) in rows.iter().enumerate() {
            for col in 0..5_u32 {
                if (bits & (1 << (4 - col))) != 0 {
                    let px = x_offset + col;
                    let py = row as u32;
                    let offset = ((py * FONT_ATLAS_WIDTH + px) * 4) as usize;
                    rgba[offset] = 255;
                    rgba[offset + 1] = 255;
                    rgba[offset + 2] = 255;
                    rgba[offset + 3] = 255;
                }
            }
        }
    }
    rgba
}

/// Compact 5x7 bitmap font for printable ASCII (uppercase + lowercase + digits + punctuation).
fn glyph_5x7(ch: u8) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        b' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        b'!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        b'"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
        b'#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
        b'$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
        b'%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        b'&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        b'\'' => [0x04, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
        b'(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        b')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        b'*' => [0x00, 0x0A, 0x04, 0x1F, 0x04, 0x0A, 0x00],
        b'+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        b',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        b'-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        b'.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04],
        b'/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        b'0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        b'1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        b'3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        b'4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        b'5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        b'6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        b'7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        b'8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        b'9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        b':' => [0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x00],
        b';' => [0x00, 0x04, 0x00, 0x00, 0x00, 0x04, 0x08],
        b'<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
        b'=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        b'>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
        b'?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        b'@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
        b'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        b'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        b'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        b'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        b'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        b'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        b'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        b'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        b'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        b'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        b'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        b'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        b'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        b'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        b'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        b'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        b'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        b'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        b'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        b'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        b'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        b'[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        b'\\' => [0x10, 0x08, 0x08, 0x04, 0x02, 0x02, 0x01],
        b']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        b'^' => [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00],
        b'_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        b'{' => [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02],
        b'|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        b'}' => [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08],
        b'~' => [0x00, 0x00, 0x08, 0x15, 0x02, 0x00, 0x00],
        _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04], // '?'
    }
}
