//! Reference consumer. Hosts can use it to rebuild the complete image, and
//! tests use it to prove that patches lead to the frame they claim.

use image::RgbImage;

use super::{Area, Body, Region, Revision, Update};
use crate::ModelScreenshotFormat;

/// Why an update could not be applied. Request again with `held()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mismatch {
    /// The update builds on a revision this canvas does not hold.
    Parent,
    /// The update is older than the pixels on this canvas.
    Stale,
    /// The image data or its placement is not valid for this canvas.
    Damaged,
    /// Crops and thumbnails are read alone, never composited.
    Standalone,
}

/// A decoded complete image and the one revision it represents.
#[derive(Default)]
pub struct Canvas {
    pixels: RgbImage,
    held: Option<Revision>,
    // Unchanged keeps the image base but confirms it at a newer frame.
    latest: Option<Revision>,
}

impl Canvas {
    #[must_use]
    pub fn held(&self) -> Option<Revision> {
        self.held
    }

    /// The current pixels, or nothing while the canvas waits for a reset.
    #[must_use]
    pub fn pixels(&self) -> Option<&RgbImage> {
        self.held.map(|_| &self.pixels)
    }

    /// Drop the pixels, for example when the share ends.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Apply a whole update or none of it. Any mismatch drops the pixels, so a
    /// gap can never be displayed as current.
    pub fn apply(&mut self, update: &Update) -> Result<(), Mismatch> {
        let result = self.try_apply(update);
        match result {
            Ok(()) => {
                self.held = Some(update.revision());
                self.latest = Some(update.source.revision);
            }
            // A late duplicate says nothing about the newer pixels here.
            Err(Mismatch::Stale | Mismatch::Standalone) => {}
            Err(_) => self.clear(),
        }
        result
    }

    fn try_apply(&mut self, update: &Update) -> Result<(), Mismatch> {
        if self
            .latest
            .is_some_and(|last| update.source.revision < last)
        {
            return Err(Mismatch::Stale);
        }
        match &update.body {
            Body::Crop { .. } | Body::Thumbnail(_) => Err(Mismatch::Standalone),
            Body::Full(image) => {
                if image.area != Area::of(image.whole) {
                    return Err(Mismatch::Damaged);
                }
                self.pixels = decode(image)?;
                Ok(())
            }
            Body::Unchanged { parent } | Body::Patches { parent, .. }
                if self.held != Some(*parent) =>
            {
                Err(Mismatch::Parent)
            }
            Body::Unchanged { .. } => Ok(()),
            Body::Patches { images, .. } => {
                for image in images {
                    let (area, whole) = (&image.area, image.whole);
                    let inside = |at: u32, length: u32, limit| {
                        at.checked_add(length).is_some_and(|end| end <= limit)
                    };
                    if whole != self.pixels.dimensions()
                        || !inside(area.x, area.width, whole.0)
                        || !inside(area.y, area.height, whole.1)
                    {
                        return Err(Mismatch::Damaged);
                    }
                    image::imageops::replace(
                        &mut self.pixels,
                        &decode(image)?,
                        area.x.into(),
                        area.y.into(),
                    );
                }
                Ok(())
            }
        }
    }
}

/// Decode only an image whose own header matches the declared size.
fn decode(region: &Region) -> Result<RgbImage, Mismatch> {
    let format = match region.format {
        ModelScreenshotFormat::Jpeg => image::ImageFormat::Jpeg,
        ModelScreenshotFormat::Webp => image::ImageFormat::WebP,
    };
    let reader =
        || image::ImageReader::with_format(std::io::Cursor::new(&region.bytes[..]), format);
    let size = (region.area.width, region.area.height);
    if reader().into_dimensions().ok() != Some(size) {
        return Err(Mismatch::Damaged);
    }
    Ok(reader()
        .decode()
        .map_err(|_| Mismatch::Damaged)?
        .into_rgb8())
}
