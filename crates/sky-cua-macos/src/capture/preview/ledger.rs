//! What a live preview knows about repaints, for checking an AppShot.
//!
//! Every frame the stream delivers counts as a repaint, including one the
//! preview drops, because equal pixels cannot rule out a change and back.
//! Anything that could hide a repaint starts a new continuity. This grants no
//! input, never extends the share and never opens a stream.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use image::RgbImage;
use sky_cua_platform::model::{ObservationEvidence as Evidence, RectF};
use sky_cua_platform::process::darwin::ProcessGeneration;

use super::latest::{Frame, Latest};
use super::native::now;
use super::{Session, Surface};
use crate::capture::{pixels, sck};

static CONTINUITY: AtomicU64 = AtomicU64::new(1);

/// A change can be presented this long after Accessibility reports it.
const SETTLE: Duration = Duration::from_millis(50);

/// A continuity and the number of repaints seen in it.
pub(crate) type Repaint = (u64, u64);

pub(super) struct Ledger<T> {
    continuity: u64,
    repaints: u64,
    /// The newest repaint is the frame held here or by the preview.
    current: bool,
    /// The newest frame once it is too old to serve. It takes the place of
    /// the served frame, so no further surface is pinned.
    still: Option<Frame<T>>,
}

impl<T> Ledger<T> {
    pub(super) fn new() -> Self {
        Self {
            continuity: CONTINUITY.fetch_add(1, Ordering::Relaxed),
            repaints: 0,
            current: false,
            still: None,
        }
    }

    pub(super) fn interrupt(&mut self) {
        *self = Self::new();
    }

    pub(super) fn repainted(&mut self) {
        self.repaints += 1;
        self.current = false;
        self.still = None;
    }

    pub(super) fn held(&mut self) {
        self.current = true;
    }

    pub(super) fn expire(&mut self, frame: Option<Frame<T>>) {
        if self.current && frame.is_some() {
            self.still = frame;
        }
    }
}

impl<T: Clone> Latest<T> {
    fn repaint(&self) -> Option<Repaint> {
        (!self.status.terminal() && self.ledger.repaints > 0)
            .then_some((self.ledger.continuity, self.ledger.repaints))
    }

    /// The newest repaint, even when it is too old for a reader.
    fn newest(&self) -> Option<(Repaint, Frame<T>)> {
        let repaint = self.repaint().filter(|_| self.ledger.current)?;
        let frame = self.ledger.still.as_ref().or(self.frame())?;
        Some((repaint, frame.clone()))
    }
}

/// A lost continuity is not evidence of a repaint.
pub(crate) fn compare(before: Repaint, now: Option<Repaint>) -> Evidence {
    match now {
        Some(now) if now == before => Evidence::Unchanged,
        Some(now) if now.0 == before.0 => Evidence::Changed,
        _ => Evidence::Unconfirmed,
    }
}

/// One live preview's repaint evidence.
#[derive(Clone)]
pub(crate) struct Witness(Arc<Session>);

/// A screenshot equal to the newest frame of a preview.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Match {
    pub repaint: Repaint,
    /// When the window server presented that frame.
    pub presented: Duration,
}

impl Witness {
    pub(crate) fn repaint(&self) -> Option<Repaint> {
        self.0.check().ok()?;
        self.0.slot().repaint()
    }

    /// Compares every pixel. Call it off the async threads.
    pub(crate) fn matches(&self, image: &RgbImage) -> Option<Match> {
        self.0.check().ok()?;
        let (repaint, frame): (_, Frame<Surface>) = self.0.slot().newest()?;
        if (image.width() as usize, image.height() as usize)
            != (frame.info.width, frame.info.height)
        {
            return None;
        }
        let row = frame.info.width * 3;
        let equal = frame.surface.with_pixels(|pixels| {
            image
                .as_raw()
                .chunks_exact(row)
                .enumerate()
                .all(|(y, rgb)| pixels.row(y).is_some_and(|bgra| same_row(rgb, bgra)))
        });
        (equal == Ok(true)).then_some(Match {
            repaint,
            presented: frame.info.display_time,
        })
    }

    /// Takes another screenshot, requested only after any change that came
    /// before this call had time to show, and compares it. The stream says
    /// nothing while a window is still, so its silence has no time.
    pub(crate) async fn sample(&self) -> Option<Match> {
        tokio::time::sleep(SETTLE).await;
        let scope = &self.0.scope;
        let pid = i32::try_from(scope.owner.pid).ok()?;
        let frame = sck::capture_window(scope.window_id, pid).await.ok()?;
        if frame.logical_rect != scope.bounds {
            return None;
        }
        let witness = self.clone();
        tokio::task::spawn_blocking(move || {
            witness.matches(&pixels::cg_image_to_rgb(&frame.image).ok()?)
        })
        .await
        .ok()?
    }
}

fn same_row(rgb: &[u8], bgra: &[u8]) -> bool {
    let (rgb, _) = rgb.as_chunks::<3>();
    let (bgra, _) = bgra.as_chunks::<4>();
    rgb.len() == bgra.len()
        && rgb
            .iter()
            .zip(bgra)
            .all(|(rgb, bgra)| rgb[0] == bgra[2] && rgb[1] == bgra[1] && rgb[2] == bgra[0])
}

/// The clock that frame times use.
pub(crate) fn clock() -> Duration {
    now()
}

/// The previews other callers opened on this backend.
#[derive(Default)]
pub(crate) struct Registry(Mutex<Vec<Weak<Session>>>);

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Registry")
    }
}

impl Registry {
    pub(super) fn add(&self, session: &Arc<Session>) {
        let mut sessions = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        sessions.retain(|session| session.strong_count() > 0);
        sessions.push(Arc::downgrade(session));
    }

    pub(crate) fn find(
        &self,
        owner: ProcessGeneration,
        window_id: u32,
        bounds: &RectF,
    ) -> Option<Witness> {
        let sessions = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        sessions
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .filter(|session| {
                let scope = &session.scope;
                scope.owner == owner && scope.window_id == window_id && scope.bounds == *bounds
            })
            .map(Witness)
            .find(|witness| witness.repaint().is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::fake;
    use super::super::{Status, latest::MAX_AGE};
    use super::*;

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn a_still_window_keeps_its_frame_until_the_next_repaint() {
        let mut slot = Latest::new(at(0));
        assert!(slot.repaint().is_none());
        slot.receive(0, Ok(fake(10)), at(10));
        let (before, frame) = slot.newest().unwrap();
        assert_eq!(*frame.surface, 10);

        // Too old for a reader, but still the newest repaint.
        let _ = slot.check(at(20) + MAX_AGE);
        assert!(slot.read(at(20) + MAX_AGE).is_err());
        assert_eq!(*slot.newest().unwrap().1.surface, 10);

        assert_eq!(compare(before, slot.repaint()), Evidence::Unchanged);

        slot.receive(0, Ok(fake(400)), at(400));
        assert_eq!(compare(before, slot.repaint()), Evidence::Changed);
        assert_eq!(*slot.newest().unwrap().1.surface, 400);
    }

    #[test]
    fn a_change_and_back_is_a_change() {
        let mut slot = Latest::new(at(0));
        slot.receive(0, Ok(fake(10)), at(10));
        let before = slot.repaint().unwrap();
        for (frame, now) in [(20, 20), (30, 30)] {
            slot.receive(0, Ok(fake(frame)), at(now));
        }
        assert_eq!(compare(before, slot.repaint()), Evidence::Changed);
    }

    #[test]
    fn a_dropped_repaint_still_counts_and_cannot_match() {
        // Out of order, from the future, and delivered too late to serve.
        for (frame, now) in [(9, 11), (100, 12), (12, 300)] {
            let mut slot = Latest::new(at(0));
            slot.receive(0, Ok(fake(10)), at(10));
            let before = slot.repaint().unwrap();
            slot.receive(0, Ok(fake(frame)), at(now));
            assert_eq!(compare(before, slot.repaint()), Evidence::Changed);
            assert!(slot.newest().is_none(), "frame={frame}");
        }
    }

    #[test]
    fn an_interruption_is_unconfirmed_rather_than_unchanged() {
        for status in [Status::Incomplete, Status::Suspended, Status::Lost] {
            let mut slot = Latest::new(at(0));
            slot.receive(0, Ok(fake(10)), at(10));
            let before = slot.repaint().unwrap();
            slot.receive(0, Err(status), at(11));
            slot.receive(0, Ok(fake(12)), at(12));
            assert_eq!(
                compare(before, slot.repaint()),
                Evidence::Unconfirmed,
                "{status:?}"
            );
        }
        let mut slot = Latest::new(at(0));
        slot.receive(0, Ok(fake(10)), at(10));
        let before = slot.repaint().unwrap();
        slot.fence(at(11));
        assert_eq!(compare(before, slot.repaint()), Evidence::Unconfirmed);
    }

    #[test]
    fn rows_compare_colour_and_length_but_not_alpha() {
        assert!(same_row(&[3, 2, 1, 6, 5, 4], &[1, 2, 3, 0, 4, 5, 6, 255]));
        assert!(!same_row(&[3, 2, 1], &[1, 2, 4, 255]));
        assert!(!same_row(&[3, 2, 1], &[1, 2, 3, 255, 4, 5, 6, 255]));
    }
}
