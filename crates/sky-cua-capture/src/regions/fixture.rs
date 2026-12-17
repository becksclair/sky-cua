//! Deterministic BGRA frames with an independent mark at known coordinates.

use std::time::Duration;

use sky_cua_platform::model::{CoordinateSpace, RectF};

use super::{Revision, Rows, Source};

/// Points. Twenty-four cells hold a tick and its checksum.
pub const MARK: (u32, u32) = (280, 40);
pub const CELL: u32 = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scene {
    /// Points and pixels per point.
    pub size: (u32, u32),
    pub scale: u32,
    pub tick: u16,
    pub caret: bool,
    /// One digit, then one word, in the text.
    pub digit: u8,
    pub word: u8,
    pub scroll: u32,
    pub animation: u32,
    /// Four separate corners and a diagonal.
    pub sparse: bool,
    pub sheet: bool,
    /// Newly revealed target button at `(x, y)` in points.
    pub target: Option<(u32, u32)>,
}

/// Dimensions of a newly revealed synthetic target in points.
pub const TARGET_SIZE: (u32, u32) = (56, 28);

impl Scene {
    pub fn new(size: (u32, u32), scale: u32) -> Self {
        Self {
            size,
            scale,
            tick: 0xC0DE,
            caret: false,
            digit: 1,
            word: 1,
            scroll: 0,
            animation: 0,
            sparse: false,
            sheet: false,
            target: None,
        }
    }

    /// Reveal a target at a deterministic pseudo-random position within the
    /// document body.
    pub fn with_random_target(self, seed: u32) -> (Self, (u32, u32)) {
        let min_x = 200.min(self.size.0.saturating_sub(TARGET_SIZE.0 + 16));
        let min_y = 110.min(self.size.1.saturating_sub(TARGET_SIZE.1 + 16));
        let span_x = self
            .size
            .0
            .saturating_sub(min_x + TARGET_SIZE.0 + 16)
            .max(1);
        let span_y = self
            .size
            .1
            .saturating_sub(min_y + TARGET_SIZE.1 + 16)
            .max(1);
        let x = min_x + hash(seed, 0x0182_0001) % span_x;
        let y = min_y + hash(seed, 0x0182_0002) % span_y;
        (
            Self {
                target: Some((x, y)),
                ..self
            },
            (x, y),
        )
    }

    /// Named changes that each start from `self`. Repeating one keeps changing.
    pub fn changes(self) -> Vec<(&'static str, Self)> {
        vec![
            ("static", self),
            (
                "caret",
                Self {
                    caret: !self.caret,
                    ..self
                },
            ),
            (
                "digit",
                Self {
                    digit: self.digit + 1,
                    ..self
                },
            ),
            (
                "word",
                Self {
                    word: self.word + 1,
                    ..self
                },
            ),
            (
                "mark",
                Self {
                    tick: self.tick ^ 0x1234,
                    ..self
                },
            ),
            (
                "sparse",
                Self {
                    sparse: !self.sparse,
                    ..self
                },
            ),
            (
                "animation",
                Self {
                    animation: self.animation + 1,
                    ..self
                },
            ),
            (
                "sheet",
                Self {
                    sheet: !self.sheet,
                    ..self
                },
            ),
            (
                "scroll",
                Self {
                    scroll: self.scroll + 36,
                    ..self
                },
            ),
        ]
    }

    pub fn draw(self) -> Frame {
        let (width, height) = (self.size.0 * self.scale, self.size.1 * self.scale);
        let mut frame = Frame {
            width,
            height,
            stride: width as usize * 4 + 64,
            bytes: vec![],
        };
        // The padding differs on every draw. Reading it would look like change.
        static DRAWN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);
        let poison = DRAWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        frame.bytes = vec![poison; frame.stride * height as usize];

        self.fill(
            &mut frame,
            (0, 0, self.size.0, self.size.1),
            [246, 246, 244],
        );
        self.fill(&mut frame, (0, 0, 180, self.size.1), [222, 226, 231]);
        for line in 0..self.size.1 / 18 {
            let y = line * 18;
            self.text(&mut frame, (12, y), 18, line);
            if y >= 96 {
                self.text(
                    &mut frame,
                    (200, y),
                    self.size.0 / 9,
                    1000 + line + self.scroll,
                );
            }
        }
        self.text(&mut frame, (200, 72), 1, 7000 + u32::from(self.digit));
        self.text(&mut frame, (230, 72), 6, 8000 + u32::from(self.word));
        if self.caret {
            self.fill(&mut frame, (420, 130, 2, 18), [20, 20, 20]);
        }
        if self.animation > 0 {
            for at in 0..400 {
                let shade = hash(at, self.animation) as u8;
                self.fill(
                    &mut frame,
                    (500 + at % 20 * 10, 200 + at / 20 * 10, 10, 10),
                    [shade, 255 - shade, shade / 2],
                );
            }
        }
        if self.sparse {
            let (right, bottom) = (self.size.0 - 9, self.size.1 - 9);
            for (x, y) in [(3, 3), (right, 3), (3, bottom), (right, bottom)] {
                self.fill(&mut frame, (x, y, 5, 5), [200, 30, 30]);
            }
            for at in 0..12 {
                self.fill(
                    &mut frame,
                    (300 + at * 16, 200 + at * 16, 6, 6),
                    [30, 90, 200],
                );
            }
        }
        if self.sheet {
            let x = self.size.0 / 2 - 170;
            self.fill(&mut frame, (x, 60, 340, 180), [252, 252, 252]);
            for line in 0..5 {
                self.text(&mut frame, (x + 24, 84 + line * 18), 28, 9000 + line);
            }
            self.fill(&mut frame, (x + 220, 196, 96, 26), [10, 110, 240]);
        }
        if let Some((tx, ty)) = self.target {
            self.fill(
                &mut frame,
                (tx, ty, TARGET_SIZE.0, TARGET_SIZE.1),
                [12, 118, 240],
            );
            self.fill(
                &mut frame,
                (tx + 4, ty + 4, TARGET_SIZE.0 - 8, TARGET_SIZE.1 - 8),
                [250, 250, 250],
            );
            self.text(&mut frame, (tx + 8, ty + 6), 4, (42_000 + tx) ^ ty);
        }
        let bits = mark_bits(self.tick);
        for index in 0..24 {
            let on = bits >> (23 - index) & 1 == 1;
            self.fill(
                &mut frame,
                (
                    MARK.0 + index % 8 * CELL,
                    MARK.1 + index / 8 * CELL,
                    CELL,
                    CELL,
                ),
                if on { [255; 3] } else { [0; 3] },
            );
        }
        frame
    }

    /// Strokes about as dense as small interface text.
    fn text(self, frame: &mut Frame, (x, y): (u32, u32), letters: u32, seed: u32) {
        for letter in 0..letters {
            let shape = hash(seed, letter);
            if shape.is_multiple_of(6) {
                continue;
            }
            for stroke in 0..4 {
                let bit = shape >> (stroke * 5 + 3);
                let (dx, dy) = (bit & 3, bit >> 2 & 7);
                let (w, h) = if bit & 1 == 0 { (1, 8) } else { (5, 1) };
                let x = x + letter * 8 + dx;
                if x + w < self.size.0 && y + 4 + dy + h < self.size.1 {
                    self.fill(frame, (x, y + 4 + dy.min(10 - h), w, h), [38, 42, 48]);
                }
            }
        }
    }

    fn fill(
        self,
        frame: &mut Frame,
        (x, y, width, height): (u32, u32, u32, u32),
        [r, g, b]: [u8; 3],
    ) {
        let s = self.scale;
        for y in y * s..((y + height) * s).min(frame.height) {
            let row = y as usize * frame.stride;
            let end = ((x + width) * s).min(frame.width) as usize * 4;
            for pixel in frame.bytes[row + (x * s) as usize * 4..row + end]
                .as_chunks_mut::<4>()
                .0
            {
                *pixel = [b, g, r, 255];
            }
        }
    }
}

fn hash(a: u32, b: u32) -> u32 {
    let mut x = a.wrapping_mul(0x9E37_79B9) ^ b.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0xC2B2_AE35);
    x ^ x >> 13
}

pub fn mark_bits(tick: u16) -> u32 {
    let check = (tick >> 8) as u8 ^ tick as u8 ^ 0xa5;
    u32::from(tick) << 8 | u32::from(check)
}

/// Read the mark back from decoded pixels. `map` turns points into a pixel.
pub fn read_mark(image: &image::RgbImage, map: impl Fn(f64, f64) -> (u32, u32)) -> Option<u16> {
    let mut bits = 0;
    for index in 0..24 {
        let x = f64::from(MARK.0 + index % 8 * CELL + CELL / 2);
        let y = f64::from(MARK.1 + index / 8 * CELL + CELL / 2);
        let (x, y) = map(x, y);
        let level = image.get_pixel_checked(x, y)?[1];
        if (70..185).contains(&level) {
            return None;
        }
        bits = bits << 1 | u32::from(level >= 185);
    }
    let tick = (bits >> 8) as u16;
    (mark_bits(tick) == bits).then_some(tick)
}

/// Confirm the newly revealed target's blue border and bright interior are
/// present at the expected desktop-point location after decode.
pub fn target_visible(
    image: &image::RgbImage,
    (tx, ty): (u32, u32),
    map: impl Fn(f64, f64) -> (u32, u32),
) -> bool {
    let (bx, by) = map(f64::from(tx + 2), f64::from(ty + 2));
    let (ix, iy) = map(f64::from(tx + TARGET_SIZE.0 - 7), f64::from(ty + 6));
    let Some(border) = image.get_pixel_checked(bx, by) else {
        return false;
    };
    let Some(interior) = image.get_pixel_checked(ix, iy) else {
        return false;
    };
    border[2] > border[0].saturating_add(100)
        && interior[0] >= 200
        && interior[1] >= 200
        && interior[2] >= 200
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    stride: usize,
    bytes: Vec<u8>,
}

impl Rows for Frame {
    fn row(&self, y: usize) -> Option<&[u8]> {
        let start = y * self.stride;
        self.bytes.get(start..start + self.width as usize * 4)
    }
}

impl Frame {
    /// A frame on a display left of and above the main one.
    pub fn source(&self, sequence: u64, scale: u32) -> Source {
        Source {
            revision: Revision {
                generation: 1,
                sequence,
            },
            presented: Duration::from_millis(sequence * 33),
            width: self.width,
            height: self.height,
            bounds: RectF {
                x: -1800.0,
                y: -240.0,
                width: f64::from(self.width / scale),
                height: f64::from(self.height / scale),
                space: CoordinateSpace::DesktopLogical,
            },
        }
    }
}
