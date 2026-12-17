//! Bounded image updates for one read-only preview subscriber, held in memory.
//!
//! The consumer names the revision it holds and receives the cheapest update
//! that leads from there to the current frame. An unknown, missed or foreign
//! revision always produces a complete image. Nothing here writes a file,
//! grants input authority or produces an action ID. Placement says where
//! pixels were observed. It is not a click target.

mod canvas;
mod layout;
mod render;

use std::hash::{BuildHasher, Hasher, RandomState};
use std::time::Duration;

use image::RgbImage;
use sky_cua_platform::diagnostics::BackendError;
use sky_cua_platform::model::RectF;

pub use canvas::{Canvas, Mismatch};
pub use layout::Area;
use layout::{TILE, coalesce, context, fit};

use crate::{ModelScreenshotFormat, encode_rgb};

/// Largest frame accepted, the same limit as the preview stream.
const MAX_SOURCE_PIXELS: usize = 16_777_216;
/// Encoded bytes allowed in one update. A default model image of pure noise
/// stays below this.
const MAX_ENCODED_BYTES: usize = 4 << 20;
const THUMBNAIL_BOUNDS: (u32, u32) = (320, 200);
/// Eight patches cost as much as the complete image near 90 percent of its
/// pixels. Stop earlier, where a complete image also serves as a reset.
const FULL_SHARE_PERCENT: u64 = 80;
/// The fastest WebP effort. On interface text it takes well under half the
/// CPU time of the saved image's setting for about a sixth more bytes.
const WEBP_METHOD: i32 = 0;

/// One observed frame within one authorized share.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Revision {
    pub generation: u64,
    pub sequence: u64,
}

/// Where and when a complete frame was presented.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub revision: Revision,
    /// Presentation time in the producer's clock. Never the encoding time.
    pub presented: Duration,
    pub width: u32,
    pub height: u32,
    /// Global desktop points covered by the frame. The origin may be negative.
    pub bounds: RectF,
}

/// Visible BGRA rows borrowed from the producer, without padding.
pub trait Rows {
    fn row(&self, y: usize) -> Option<&[u8]>;
}

/// What the consumer can do with the answer, and the revision it holds now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Request {
    /// Paste patches onto a complete image it already decoded. Name the
    /// revision of that image, as [`Canvas::held`] does. A crop is not one.
    Composite(Option<Revision>),
    /// Read every image alone, after having seen this revision.
    Standalone(Option<Revision>),
    /// A small image of the whole source. Never a base for a partial update.
    Thumbnail(Option<Revision>),
}

/// Encoded pixels and their exact position in the source.
#[derive(Clone, PartialEq)]
pub struct Region {
    pub bytes: Box<[u8]>,
    pub format: ModelScreenshotFormat,
    /// Size of the whole source at this region's scale.
    pub whole: (u32, u32),
    /// Encoded pixels within `whole`. The image size is this area's size.
    pub area: Area,
}

impl std::fmt::Debug for Region {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Region")
            .field("bytes", &self.bytes.len())
            .field("format", &self.format)
            .field("whole", &self.whole)
            .field("area", &self.area)
            .finish()
    }
}

impl Region {
    /// Desktop points covered by this image at the time of `source`.
    /// A description of an observation, never a click target.
    #[must_use]
    pub fn observed_at(&self, source: &Source) -> RectF {
        let bounds = &source.bounds;
        let x = bounds.width / f64::from(self.whole.0);
        let y = bounds.height / f64::from(self.whole.1);
        RectF {
            x: bounds.x + f64::from(self.area.x) * x,
            y: bounds.y + f64::from(self.area.y) * y,
            width: f64::from(self.area.width) * x,
            height: f64::from(self.area.height) * y,
            space: bounds.space.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    /// `source` was compared with `parent` and every pixel matched.
    Unchanged { parent: Revision },
    /// Every pixel that differs from `parent`, for a compositing consumer.
    Patches {
        parent: Revision,
        images: Vec<Region>,
    },
    /// One image around everything that differs from `parent`.
    Crop { parent: Revision, image: Region },
    /// Too small or too compressed to serve as a base.
    Thumbnail(Region),
    /// A reset. Needs no parent.
    Full(Region),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Update {
    pub source: Source,
    pub body: Body,
}

impl Update {
    /// The revision to name in the next request once this update is applied.
    #[must_use]
    pub fn revision(&self) -> Revision {
        match self.body {
            Body::Unchanged { parent } => parent,
            _ => self.source.revision,
        }
    }

    #[must_use]
    pub fn images(&self) -> &[Region] {
        match &self.body {
            Body::Unchanged { .. } => &[],
            Body::Patches { images, .. } => images,
            Body::Crop { image, .. } | Body::Thumbnail(image) | Body::Full(image) => {
                std::slice::from_ref(image)
            }
        }
    }

    #[must_use]
    pub fn encoded_bytes(&self) -> usize {
        self.images().iter().map(|image| image.bytes.len()).sum()
    }
}

#[derive(Debug)]
pub enum Fault {
    /// Frame geometry is empty, too large or inconsistent.
    Unsupported,
    /// The producer's rows ended early.
    Incomplete,
    /// The frame precedes the revision the consumer already holds.
    Stale,
    /// The share ended before encoding finished.
    Cancelled,
    /// The update exceeds its byte limit. Nothing was published.
    TooLarge,
    Encode(BackendError),
}

/// Output bounds for one subscriber.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    bounds: (u32, u32),
    format: ModelScreenshotFormat,
    quality: u8,
    max_bytes: usize,
}

impl Limits {
    /// The configured model image size, format and quality.
    #[must_use]
    pub fn model() -> Self {
        let settings = crate::ModelImageSettings::from_env(&sky_cua_platform::Env::process());
        Self {
            bounds: settings.bounds,
            format: settings.format,
            quality: settings.quality,
            max_bytes: MAX_ENCODED_BYTES,
        }
    }

    /// Tightens dimensions and encoded byte ceiling for a bounded scope while
    /// preserving the configured model format and quality.
    #[must_use]
    pub fn bounded(mut self, bounds: (u32, u32), max_bytes: usize) -> Self {
        self.bounds = (
            self.bounds.0.min(bounds.0).max(1),
            self.bounds.1.min(bounds.1).max(1),
        );
        self.max_bytes = self.max_bytes.min(max_bytes).max(1);
        self
    }

    #[must_use]
    pub fn bounds(&self) -> (u32, u32) {
        self.bounds
    }

    #[must_use]
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }
}

/// What the consumer has of a revision, from least to most.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Detail {
    /// A thumbnail. No partial update may build on it.
    Overview,
    /// Complete once, then crops read alone. No composite may build on it.
    Read,
    /// Every pixel of the model image.
    Complete,
}

struct Baseline {
    revision: Revision,
    size: (u32, u32),
    bounds: RectF,
    detail: Detail,
    tiles: Vec<u64>,
}

/// Change tracking for exactly one subscriber. It keeps keyed tile hashes for
/// at most two revisions and never a pixel, surface or encoded image.
pub struct Regions {
    limits: Limits,
    keys: RandomState,
    /// The revision the consumer confirmed by naming it.
    held: Option<Baseline>,
    /// Published, but not yet named by the consumer.
    sent: Option<Baseline>,
}

impl Regions {
    #[must_use]
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            keys: RandomState::new(),
            held: None,
            sent: None,
        }
    }

    /// Forget every revision. The next answer is complete.
    pub fn clear(&mut self) {
        self.held = None;
        self.sent = None;
    }

    /// Heap bytes held between updates.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        [&self.held, &self.sent]
            .into_iter()
            .flatten()
            .map(|base| base.tiles.capacity() * size_of::<u64>())
            .sum()
    }

    /// Compare a frame and copy only the pixels the answer needs. Call this
    /// while the rows are borrowed, then encode the draft after releasing them.
    pub fn prepare(
        &mut self,
        source: Source,
        rows: &impl Rows,
        request: Request,
    ) -> Result<Draft, Fault> {
        let size = (source.width, source.height);
        if size.0 == 0
            || size.1 == 0
            || size.0 as usize * size.1 as usize > MAX_SOURCE_PIXELS
            || !(source.bounds.width > 0.0 && source.bounds.height > 0.0)
        {
            return Err(Fault::Unsupported);
        }
        let (named, needed) = match request {
            Request::Composite(base) => (base, Detail::Complete),
            Request::Standalone(base) => (base, Detail::Read),
            Request::Thumbnail(base) => (base, Detail::Overview),
        };
        self.confirm(named);
        let held = self.held.as_ref();
        // Not even a complete image may take the consumer back in time.
        if held.is_some_and(|base| base.revision > source.revision) {
            return Err(Fault::Stale);
        }
        let base = held.filter(|base| {
            base.revision.generation == source.revision.generation
                && base.size == size
                && base.bounds == source.bounds
                && base.detail >= needed
        });

        let unchanged = |parent| Draft {
            limits: self.limits,
            source: source.clone(),
            plan: Plan::Unchanged { parent },
            fallback: None,
            tiles: vec![],
        };
        if let Some(base) = base.filter(|base| base.revision == source.revision) {
            return Ok(unchanged(base.revision));
        }
        let tiles = self.hash_tiles(rows, size).ok_or(Fault::Incomplete)?;
        if let Some(base) = base.filter(|base| base.tiles == tiles) {
            return Ok(unchanged(base.revision));
        }

        let full = fit(size, self.limits.bounds);
        let thumbnail = || {
            let (w, h) = self.limits.bounds;
            fit(size, (w.min(THUMBNAIL_BOUNDS.0), h.min(THUMBNAIL_BOUNDS.1)))
        };
        let pixels = |whole, area| render::area(rows, size, whole, area).ok_or(Fault::Incomplete);
        let image = |whole, area| {
            Ok(Pixels {
                rgb: pixels(whole, area)?,
                whole,
                area,
            })
        };
        let budget = u64::from(full.0) * u64::from(full.1) * FULL_SHARE_PERCENT / 100;
        let plan = match (request, base) {
            (Request::Thumbnail(_), _) => {
                let whole = thumbnail();
                Plan::Thumbnail(image(whole, Area::of(whole))?)
            }
            (Request::Composite(_), Some(base)) => {
                let areas = coalesce(size, &base.tiles, &tiles)
                    .into_iter()
                    .map(|area| area.scaled(size, full))
                    .collect::<Vec<_>>();
                if areas.iter().map(Area::pixels).sum::<u64>() <= budget {
                    Plan::Patches {
                        parent: base.revision,
                        images: areas
                            .into_iter()
                            .map(|area| image(full, area))
                            .collect::<Result<_, Fault>>()?,
                    }
                } else {
                    Plan::Full(image(full, Area::of(full))?)
                }
            }
            (Request::Standalone(_), Some(base)) => {
                let area = context(
                    size,
                    &source.bounds,
                    coalesce(size, &base.tiles, &tiles)
                        .into_iter()
                        .reduce(Area::union)
                        .ok_or(Fault::Incomplete)?,
                );
                // Keep native detail when the crop fits the image bounds.
                let whole = fit_crop(size, area, self.limits.bounds);
                let crop = area.scaled(size, whole);
                if crop.pixels() <= budget {
                    Plan::Crop {
                        parent: base.revision,
                        image: image(whole, crop)?,
                    }
                } else {
                    Plan::Full(image(full, Area::of(full))?)
                }
            }
            (_, None) => Plan::Full(image(full, Area::of(full))?),
        };
        // Once the rows are gone, an oversized answer needs a ready fallback.
        let area: u64 = plan.images().iter().map(|image| image.area.pixels()).sum();
        let fallback = if needed == Detail::Overview || area * 3 < self.limits.max_bytes as u64 {
            None
        } else {
            let whole = thumbnail();
            Some(image(whole, Area::of(whole))?)
        };
        Ok(Draft {
            limits: self.limits,
            source,
            plan,
            fallback,
            tiles,
        })
    }

    /// Record an update at the moment it is handed to the consumer. A draft
    /// that was cancelled or failed validation must not be published.
    pub fn publish(&mut self, encoded: Encoded) -> Update {
        let Encoded { update, tiles } = encoded;
        if !matches!(update.body, Body::Unchanged { .. }) {
            self.sent = Some(Baseline {
                revision: update.source.revision,
                size: (update.source.width, update.source.height),
                bounds: update.source.bounds.clone(),
                detail: match update.body {
                    Body::Thumbnail(_) => Detail::Overview,
                    Body::Crop { .. } => Detail::Read,
                    _ => Detail::Complete,
                },
                tiles,
            });
        }
        update
    }

    /// Only a revision this tracker published can serve as a base. If the
    /// consumer still names the older one, the newer update was lost.
    fn confirm(&mut self, named: Option<Revision>) {
        let is = |base: &Option<Baseline>| {
            named.is_some() && base.as_ref().map(|base| base.revision) == named
        };
        if is(&self.sent) {
            self.held = self.sent.take();
        } else if !is(&self.held) {
            self.held = None;
        }
        self.sent = None;
    }

    fn hash_tiles(&self, rows: &impl Rows, (width, height): (u32, u32)) -> Option<Vec<u64>> {
        let columns = width.div_ceil(TILE) as usize;
        let bytes = width as usize * 4;
        let mut tiles = Vec::with_capacity(columns * height.div_ceil(TILE) as usize);
        let mut hashers = Vec::with_capacity(columns);
        for top in (0..height).step_by(TILE as usize) {
            hashers.clear();
            hashers.resize_with(columns, || self.keys.build_hasher());
            for y in top..(top + TILE).min(height) {
                let row = rows.row(y as usize).filter(|row| row.len() == bytes)?;
                for (hasher, tile) in hashers.iter_mut().zip(row.chunks(TILE as usize * 4)) {
                    hasher.write(tile);
                }
            }
            tiles.extend(hashers.iter().map(Hasher::finish));
        }
        Some(tiles)
    }
}

/// Scale the whole source so that `crop` fits `bounds`, never enlarging it.
fn fit_crop(size: (u32, u32), crop: Area, bounds: (u32, u32)) -> (u32, u32) {
    if crop.width <= bounds.0 && crop.height <= bounds.1 {
        return size;
    }
    // The global pixel grid rounds the crop's start down and its end up.
    // Leave room for the extra pixel on either axis after scaling.
    let fitted = fit((crop.width, crop.height), (bounds.0 - 1, bounds.1 - 1));
    let scale = |whole: u32, from: u32, to: u32| {
        (u64::from(whole) * u64::from(to) / u64::from(from)).max(1) as u32
    };
    (
        scale(size.0, crop.width, fitted.0),
        scale(size.1, crop.height, fitted.1),
    )
}

struct Pixels {
    rgb: RgbImage,
    whole: (u32, u32),
    area: Area,
}

enum Plan {
    Unchanged {
        parent: Revision,
    },
    Patches {
        parent: Revision,
        images: Vec<Pixels>,
    },
    Crop {
        parent: Revision,
        image: Pixels,
    },
    Thumbnail(Pixels),
    Full(Pixels),
}

impl Plan {
    fn images(&self) -> &[Pixels] {
        match self {
            Self::Unchanged { .. } => &[],
            Self::Patches { images, .. } => images,
            Self::Crop { image, .. } | Self::Thumbnail(image) | Self::Full(image) => {
                std::slice::from_ref(image)
            }
        }
    }
}

/// Copied pixels waiting for the encoder. Holds no surface.
pub struct Draft {
    limits: Limits,
    source: Source,
    plan: Plan,
    fallback: Option<Pixels>,
    tiles: Vec<u64>,
}

/// A finished update that nobody has received yet.
pub struct Encoded {
    update: Update,
    tiles: Vec<u64>,
}

impl Draft {
    /// Uncompressed bytes copied out of the frame.
    #[must_use]
    pub fn copied_bytes(&self) -> usize {
        self.plan
            .images()
            .iter()
            .chain(&self.fallback)
            .map(|image| image.rgb.as_raw().len())
            .sum()
    }

    /// Compress away from the producer. `live` is checked around every image.
    pub fn encode(self, live: impl Fn() -> bool) -> Result<Encoded, Fault> {
        let Self {
            limits,
            source,
            plan,
            fallback,
            tiles,
        } = self;
        let encode = |image: Pixels| -> Result<Region, Fault> {
            if !live() {
                return Err(Fault::Cancelled);
            }
            let bytes = encode_rgb(&image.rgb, limits.format, limits.quality, WEBP_METHOD)
                .map_err(Fault::Encode)?;
            if !live() {
                return Err(Fault::Cancelled);
            }
            Ok(Region {
                bytes: bytes.into_boxed_slice(),
                format: limits.format,
                whole: image.whole,
                area: image.area,
            })
        };
        let body = match plan {
            Plan::Unchanged { parent } => Body::Unchanged { parent },
            Plan::Patches { parent, images } => Body::Patches {
                parent,
                images: images.into_iter().map(encode).collect::<Result<_, _>>()?,
            },
            Plan::Crop { parent, image } => Body::Crop {
                parent,
                image: encode(image)?,
            },
            Plan::Thumbnail(image) => Body::Thumbnail(encode(image)?),
            Plan::Full(image) => Body::Full(encode(image)?),
        };
        let mut update = Update { source, body };
        if update.encoded_bytes() > limits.max_bytes {
            update.body = Body::Thumbnail(encode(fallback.ok_or(Fault::TooLarge)?)?);
            if update.encoded_bytes() > limits.max_bytes {
                return Err(Fault::TooLarge);
            }
        }
        Ok(Encoded { update, tiles })
    }
}

#[cfg(all(test, unix))]
mod cost;
#[cfg(test)]
mod fixture;
#[cfg(test)]
mod tests;
