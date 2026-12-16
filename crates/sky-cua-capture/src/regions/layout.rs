//! Which source pixels an update covers.

use sky_cua_platform::model::RectF;

/// Source pixels per comparison tile. Small enough to keep a caret cheap.
pub(super) const TILE: u32 = 32;
const MAX_PATCHES: usize = 8;
/// Extra source pixels worth encoding to avoid one more image.
const MERGE_PIXELS: u64 = 16 * (TILE as u64) * (TILE as u64);
/// Smallest crop a standalone reader gets, and its margin, in desktop points.
const CONTEXT: (f64, f64) = (320.0, 240.0);
const MARGIN: f64 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Area {
    pub(super) fn of((width, height): (u32, u32)) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    pub(super) fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    pub(super) fn right(&self) -> u32 {
        self.x + self.width
    }

    pub(super) fn bottom(&self) -> u32 {
        self.y + self.height
    }

    pub(super) fn union(self, other: Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        Self {
            x,
            y,
            width: self.right().max(other.right()) - x,
            height: self.bottom().max(other.bottom()) - y,
        }
    }

    /// Every pixel of the scaled image that any pixel of this area touches.
    pub(super) fn scaled(self, from: (u32, u32), to: (u32, u32)) -> Self {
        let start =
            |at: u32, from: u32, to: u32| (u64::from(at) * u64::from(to) / u64::from(from)) as u32;
        let end = |at: u32, from: u32, to: u32| {
            (u64::from(at) * u64::from(to)).div_ceil(u64::from(from)) as u32
        };
        let (x, y) = (start(self.x, from.0, to.0), start(self.y, from.1, to.1));
        Self {
            x,
            y,
            width: end(self.right(), from.0, to.0) - x,
            height: end(self.bottom(), from.1, to.1) - y,
        }
    }
}

/// Aspect-preserving size within `bounds`. Never enlarges the source.
pub(super) fn fit(size: (u32, u32), bounds: (u32, u32)) -> (u32, u32) {
    let ratio = (f64::from(bounds.0) / f64::from(size.0))
        .min(f64::from(bounds.1) / f64::from(size.1))
        .min(1.0);
    let scale = |length: u32| ((f64::from(length) * ratio).round() as u32).max(1);
    (scale(size.0), scale(size.1))
}

/// Cover every differing tile with at most `MAX_PATCHES` areas. One pass over
/// the changed runs keeps a checkerboard as cheap as a single block.
pub(super) fn coalesce(size: (u32, u32), before: &[u64], after: &[u64]) -> Vec<Area> {
    let columns = size.0.div_ceil(TILE) as usize;
    let mut areas = Vec::<Area>::with_capacity(MAX_PATCHES + 1);
    for (row, (before, after)) in before
        .chunks(columns)
        .zip(after.chunks(columns))
        .enumerate()
    {
        let mut column = 0;
        while column < columns {
            let run = before[column..]
                .iter()
                .zip(&after[column..])
                .take_while(|(a, b)| a != b)
                .count();
            if run > 0 {
                let (x, y) = (column as u32 * TILE, row as u32 * TILE);
                add(
                    &mut areas,
                    Area {
                        x,
                        y,
                        width: (x + run as u32 * TILE).min(size.0) - x,
                        height: (y + TILE).min(size.1) - y,
                    },
                );
            }
            column += run + 1;
        }
    }
    areas
}

fn add(areas: &mut Vec<Area>, mut area: Area) {
    loop {
        let nearest = areas
            .iter()
            .enumerate()
            .map(|(index, other)| {
                let separate = area.pixels() + other.pixels();
                (area.union(*other).pixels().saturating_sub(separate), index)
            })
            .min();
        match nearest {
            Some((extra, index)) if extra <= MERGE_PIXELS || areas.len() == MAX_PATCHES => {
                area = area.union(areas.swap_remove(index));
            }
            _ => break areas.push(area),
        }
    }
}

/// Widen a change until a reader who sees only this image can interpret it.
pub(super) fn context(size: (u32, u32), bounds: &RectF, change: Area) -> Area {
    let widen = |at: u32, length: u32, limit: u32, points: f64, least: f64| {
        let pixels = f64::from(limit) / points;
        let wanted = (f64::from(length) + 2.0 * MARGIN * pixels).max(least * pixels);
        let wanted = (wanted.ceil() as u32).clamp(length, limit);
        let start = (at + length / 2).saturating_sub(wanted / 2);
        (start.min(limit - wanted), wanted)
    };
    let (x, width) = widen(change.x, change.width, size.0, bounds.width, CONTEXT.0);
    let (y, height) = widen(change.y, change.height, size.1, bounds.height, CONTEXT.1);
    Area {
        x,
        y,
        width,
        height,
    }
}
