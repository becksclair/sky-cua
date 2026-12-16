//! Encoded changes for the one subscriber of a window preview.
//!
//! Pixels are compared and copied while the surface is borrowed, then encoded
//! off the runtime while the preview repeats its ownership check. An update
//! leaves here only after that check and while the share is still current.
//! Nothing is written to disk and no update grants input authority.

use std::sync::Arc;

pub use sky_cua_capture::regions::{
    Area, Body, Canvas, Fault, Limits, Mismatch, Region, Request, Revision, Source, Update,
};
use sky_cua_capture::regions::{Regions, Rows};
use tokio::sync::{Semaphore, oneshot};

use super::{FrameInfo, Pixels, Preview, Status, latest::MAX_AGE};

#[derive(Debug)]
pub enum Unavailable {
    /// The share paused or ended. Clear any displayed image if it is terminal.
    Preview(Status),
    Region(Fault),
}

impl From<Status> for Unavailable {
    fn from(status: Status) -> Self {
        Self::Preview(status)
    }
}

impl From<Fault> for Unavailable {
    fn from(fault: Fault) -> Self {
        Self::Region(fault)
    }
}

impl Rows for Pixels<'_> {
    fn row(&self, y: usize) -> Option<&[u8]> {
        Pixels::row(self, y)
    }
}

fn source(info: &FrameInfo) -> Result<Source, Fault> {
    let length = |length: usize| u32::try_from(length).map_err(|_| Fault::Unsupported);
    Ok(Source {
        revision: Revision {
            generation: info.generation,
            sequence: info.sequence,
        },
        presented: info.display_time,
        width: length(info.width)?,
        height: length(info.height)?,
        bounds: info.scope.bounds.clone(),
    })
}

/// A preview and its change tracker. Dropping it ends the share.
pub struct RegionPreview {
    preview: Preview,
    regions: Regions,
    /// An abandoned call may still hold its copied pixels in the encoder.
    encoder: Arc<Semaphore>,
}

impl RegionPreview {
    #[must_use]
    pub fn new(preview: Preview, limits: Limits) -> Self {
        Self {
            preview,
            regions: Regions::new(limits),
            encoder: Arc::new(Semaphore::new(1)),
        }
    }

    /// The change from the revision the caller holds to the newest frame.
    /// Errors publish nothing and leave the caller's revision usable, so a
    /// later request with the same revision needs no reset.
    pub async fn next(&mut self, request: Request) -> Result<Update, Unavailable> {
        let result = self.update(request).await;
        if matches!(&result, Err(Unavailable::Preview(status)) if status.terminal()) {
            self.regions.clear();
        }
        result
    }

    async fn update(&mut self, request: Request) -> Result<Update, Unavailable> {
        let slot = self
            .encoder
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Status::Stopped)?;
        let session = self.preview.session.clone();
        let regions = &mut self.regions;
        let (done, encoded) = oneshot::channel();
        let (frame, invalidations) = self
            .preview
            .read(|info, pixels| {
                let invalidations = session.slot().invalidations;
                #[cfg(test)]
                tests::reached(tests::Step::Compare);
                let draft = regions.prepare(source(info)?, &pixels, request)?;
                #[cfg(test)]
                tests::copied(draft.copied_bytes());
                let session = session.clone();
                tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    #[cfg(test)]
                    tests::reached(tests::Step::Encode);
                    // The receiver is gone once the caller gives up or fails.
                    let result = draft.encode(|| !done.is_closed() && session.check().is_ok());
                    #[cfg(test)]
                    tests::reached(tests::Step::Done);
                    let _ = done.send(result);
                });
                Ok::<_, Fault>((info.clone(), invalidations))
            })
            .await??;

        let encoded = encoded.await.map_err(|_| Status::Lost)?;
        // The share may have changed after the final read check. Report its
        // reason rather than a cancelled encode.
        self.preview.session.check()?;
        if self.preview.session.slot().invalidations != invalidations || frame.age() > MAX_AGE {
            return Err(Status::Stale.into());
        }
        Ok(self.regions.publish(encoded?))
    }

    /// Heap bytes held between updates. No pixels are among them.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.regions.retained_bytes()
    }

    /// Invalidate immediately and wait for native capture shutdown.
    pub async fn stop(self) -> Result<(), Status> {
        self.preview.stop().await
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(super) use tests::record_dirty;
#[cfg(test)]
mod live;
