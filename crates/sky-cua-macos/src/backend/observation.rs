//! Samples what an AppShot depends on, before and after its read.
//!
//! The cheap sample reads only the window server, the process table and the
//! current grants. Repaint and Accessibility checks run only while another
//! caller's preview of the same window is live. An AppShot never opens one.
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use sky_cua_platform::model::{
    ObservationAuthority, ObservationClose, ObservationDisplay, ObservationEvidence as Evidence,
    ObservationMark, ObservationSurface,
};
use sky_cua_platform::process::darwin::{ProcessGeneration, process_generation};

use super::*;
use crate::ax::Reread;
use crate::capture::preview;
use sky_cua_macos_core::effects::Effects;

/// As many reads as the AX runtime retains.
const READS: usize = 16;

#[derive(Debug, Default)]
pub(super) struct Observations {
    reads: Mutex<VecDeque<Read>>,
    pub(super) effects: Effects,
}

/// What one read retained, so it can be checked or released by snapshot.
#[derive(Debug)]
struct Read {
    snapshot: String,
    reference: Option<String>,
    matched: Option<preview::Match>,
    /// Raises that only this read reports.
    raised: Vec<DiagnosticEntry>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Observations {
    pub(super) fn record(
        &self,
        snapshot: &str,
        reference: Option<String>,
        matched: Option<preview::Match>,
    ) {
        let mut reads = lock(&self.reads);
        reads.push_back(Read {
            snapshot: snapshot.to_owned(),
            reference,
            matched,
            raised: Vec::new(),
        });
        if reads.len() > READS {
            reads.pop_front();
        }
    }

    fn matched(&self, snapshot: &str) -> Option<preview::Match> {
        lock(&self.reads)
            .iter()
            .find(|read| read.snapshot == snapshot)?
            .matched
    }

    fn remove(&self, snapshot: &str) -> Option<Read> {
        let mut reads = lock(&self.reads);
        let index = reads.iter().position(|read| read.snapshot == snapshot)?;
        reads.remove(index)
    }

    /// See [`Effects::pending`].
    fn pending(&self, owner: ProcessGeneration, frame: Option<Duration>) -> bool {
        self.effects.pending(owner, frame)
    }
}

/// Releases one read unless it becomes a snapshot. This also covers a request
/// that was dropped at its deadline.
pub(super) struct Provisional<'a> {
    backend: &'a MacosDesktopBackend,
    snapshot: Option<String>,
}

impl Provisional<'_> {
    pub(super) fn keep(mut self) {
        self.snapshot = None;
    }
}

impl Drop for Provisional<'_> {
    fn drop(&mut self) {
        if let Some(snapshot) = &self.snapshot {
            self.backend.discard(snapshot);
        }
    }
}

/// The epoch moves on each observed change, so a revoked grant that returns
/// does not restore an older mark. Without a `screen_capture` answer the last
/// one stands. Post Event is left out, because no observation depends on it
/// and every input checks it.
fn authority(screen_capture: Option<bool>) -> ObservationAuthority {
    type Seen = (bool, bool, bool);
    static LAST: Mutex<Option<(Seen, u64)>> = Mutex::new(None);
    let accessibility = permissions::accessibility();
    let console = crate::console::active();
    let mut last = lock(&LAST);
    let screen_capture = screen_capture
        .or_else(|| last.map(|((_, screen_capture, _), _)| screen_capture))
        .unwrap_or(false);
    let current = (accessibility, screen_capture, console);
    let epoch = match *last {
        Some((previous, epoch)) if previous == current => epoch,
        Some((_, epoch)) => epoch + 1,
        None => 0,
    };
    *last = Some((current, epoch));
    ObservationAuthority {
        epoch,
        accessibility,
    }
}

fn service() -> u64 {
    static SERVICE: OnceLock<u64> = OnceLock::new();
    *SERVICE.get_or_init(|| {
        process_generation(std::process::id()).map_or(0, |process| process.started_at_micros)
    })
}

/// The image counts only if it equals the one frame that was current from the
/// start. A screenshot of a state that the stream coalesced away matches none.
fn image_evidence(
    opened: preview::Repaint,
    now: Option<preview::Repaint>,
    matched: Option<preview::Match>,
) -> Evidence {
    match preview::compare(opened, now) {
        Evidence::Unchanged if matched.is_none_or(|m| m.repaint != opened) => Evidence::Unconfirmed,
        evidence => evidence,
    }
}

impl MacosDesktopBackend {
    pub(super) fn provisional(&self, snapshot: &str) -> Provisional<'_> {
        Provisional {
            backend: self,
            snapshot: Some(snapshot.to_owned()),
        }
    }

    pub(super) fn discard(&self, snapshot: &str) {
        let read = self.observations.remove(snapshot);
        let (reference, raised) = read
            .map(|read| (read.reference, read.raised))
            .unwrap_or_default();
        self.order.restore(raised);
        self.ax.forget(snapshot, reference.as_deref());
    }

    /// Raises for a recorded read to report. If the read is discarded, the
    /// next action or read reports them instead.
    pub(super) fn raises(&self, snapshot: &str) -> Vec<DiagnosticEntry> {
        let mut reads = lock(&self.observations.reads);
        let Some(read) = reads.iter_mut().find(|read| read.snapshot == snapshot) else {
            return Vec::new();
        };
        read.raised = self.order.take();
        read.raised.clone()
    }

    /// A live preview of `window`, for checking its screenshot.
    pub(super) fn witness(&self, window: &crate::types::MacWindow) -> Option<preview::Witness> {
        let owner = process_generation(u32::try_from(window.pid).ok()?)?;
        self.previews.find(owner, window.window_id, &window.bounds)
    }

    pub(super) async fn open(&self, window: &WindowInfo) -> Result<ObservationMark, BackendError> {
        let mark = window
            .pid
            .zip(window.window_id.trim().parse().ok())
            .and_then(|(pid, id)| {
                let grants = permissions::for_read();
                self.sample(pid, id, Some(grants.screen_capture))
            })
            .ok_or_else(|| {
                BackendError::new(
                    BackendErrorCode::InvalidRequest,
                    format!("macOS window {} is no longer on screen", window.window_id),
                )
            })?;
        if mark.repaint.is_some() && mark.authority.accessibility {
            self.ax.watch(mark.pid as i32).await;
        }
        Ok(mark)
    }

    pub(super) fn sample(
        &self,
        pid: u32,
        window_id: u32,
        screen_capture: Option<bool>,
    ) -> Option<ObservationMark> {
        let owner = process_generation(pid)?;
        let rows = windows::surfaces(pid as i32);
        let (_, frame) = rows.iter().find(|(id, _)| *id == window_id)?;
        let leads = rows.first().is_some_and(|(id, _)| *id == window_id);
        let frame = frame.clone();
        let repaint = self
            .previews
            .find(owner, window_id, &frame)
            .and_then(|witness| witness.repaint());
        let mut surfaces: Vec<_> = rows
            .into_iter()
            .map(|(window_id, frame)| ObservationSurface { window_id, frame })
            .collect();
        // Stacking order is not ownership.
        surfaces.sort_unstable_by_key(|surface| surface.window_id);
        Some(ObservationMark {
            service: service(),
            authority: authority(screen_capture),
            pid,
            started_at: owner.started_at_micros,
            window_id,
            frame,
            focused: leads && windows::front_process_pid() == Some(pid as i32),
            surfaces,
            displays: displays::enumerate_displays()
                .into_iter()
                .map(|display| ObservationDisplay {
                    display_id: display.display_id,
                    frame: Some(display.logical_rect),
                    scale: display.scale_factor,
                })
                .collect(),
            repaint,
        })
    }

    pub(super) async fn close(
        &self,
        snapshot: &AppStateSnapshot,
        opened: &ObservationMark,
    ) -> ObservationClose {
        let owner = ProcessGeneration {
            pid: opened.pid,
            started_at_micros: opened.started_at,
        };
        let matched = self.observations.matched(&snapshot.snapshot_id);
        // The service asks for Screen Recording again before it publishes.
        let sample = || self.sample(opened.pid, opened.window_id, None);
        let holds = |now: &Option<ObservationMark>| {
            opened.lost(now.as_ref()).is_none()
                && now.as_ref().is_some_and(|now| now.frame == opened.frame)
        };
        let mut close = ObservationClose {
            now: sample(),
            attachments: Evidence::Missing,
            pixels: Evidence::Missing,
            semantics: Evidence::Missing,
            effect_pending: false,
        };
        if !holds(&close.now) {
            return close;
        }
        if let Some(repaint) = opened.repaint {
            (close.pixels, close.semantics) = self.settle(snapshot, opened, repaint, matched).await;
            close.now = sample();
            if !holds(&close.now) {
                return close;
            }
        }
        if let Some(now) = &close.now {
            close.attachments = self.attachments(&snapshot.snapshot_id, opened, now).await;
        }
        // Last, because a worker whose request ended can still write.
        let frame = opened
            .repaint
            .map(|_| matched.map_or(Duration::ZERO, |matched| matched.presented));
        close.effect_pending = self.observations.pending(owner, frame);
        close
    }

    /// Ties the screenshot to one repaint, and that repaint to two equal
    /// Accessibility reads.
    async fn settle(
        &self,
        snapshot: &AppStateSnapshot,
        opened: &ObservationMark,
        repaint: preview::Repaint,
        matched: Option<preview::Match>,
    ) -> (Evidence, Evidence) {
        let owner = ProcessGeneration {
            pid: opened.pid,
            started_at_micros: opened.started_at,
        };
        let witness = self.previews.find(owner, opened.window_id, &opened.frame);
        let current = witness.as_ref().and_then(|witness| witness.repaint());
        let mut pixels = image_evidence(repaint, current, matched);

        let mut semantics = Evidence::Missing;
        if pixels == Evidence::Unchanged
            && let Some(witness) = witness
        {
            semantics = self.reread(snapshot, opened.window_id).await;
            if semantics == Evidence::Unchanged {
                // Requested after the second read, so it covers both reads.
                let sampled = witness.sample().await;
                pixels = image_evidence(repaint, witness.repaint(), sampled);
            }
        }
        if opened.authority.accessibility {
            // Always ends the subscription.
            let signals = self.ax.signals(opened.pid as i32).await;
            if semantics != Evidence::Missing && signals != Evidence::Unchanged {
                semantics = match (semantics, signals) {
                    (Evidence::Changed, _) | (_, Evidence::Changed) => Evidence::Changed,
                    _ => Evidence::Unconfirmed,
                };
            }
        }
        (pixels, semantics)
    }

    async fn reread(&self, snapshot: &AppStateSnapshot, window_id: u32) -> Evidence {
        let id = &snapshot.snapshot_id;
        let reference = snapshot
            .elements
            .iter()
            .find_map(|element| element.backend_ref.as_deref());
        // A Chromium page can change without any notification. A partial tree
        // has nothing complete to compare.
        if !matches!(self.ax.chromium_snapshot(id, window_id), Ok(false))
            || snapshot
                .diagnostics
                .iter()
                .any(|entry| entry.code.starts_with("Accessibility"))
        {
            return Evidence::Missing;
        }
        let (Some(reference), Some(capture)) = (reference, &snapshot.capture) else {
            return Evidence::Missing;
        };
        let mut again = match self.ax.reread(id, window_id, reference).await {
            Reread::Same(elements) => elements,
            Reread::Changed => return Evidence::Changed,
            Reread::Unconfirmed => return Evidence::Unconfirmed,
        };
        if crate::coords::project_element_bounds(&mut again, capture).is_err() {
            return Evidence::Unconfirmed;
        }
        let mut before = snapshot.elements.clone();
        for element in before.iter_mut().chain(&mut again) {
            element.backend_ref = None;
        }
        if before == again {
            Evidence::Unchanged
        } else {
            Evidence::Changed
        }
    }

    /// Equal server rows settle this without asking the application.
    async fn attachments(
        &self,
        snapshot: &str,
        opened: &ObservationMark,
        now: &ObservationMark,
    ) -> Evidence {
        let observed = self.ax.attached(snapshot, opened.window_id);
        let present = |child: &crate::types::MacWindow| {
            now.surfaces
                .iter()
                .any(|row| row.window_id == child.window_id && row.frame == child.bounds)
        };
        if now.surfaces == opened.surfaces && observed.iter().flatten().all(present) {
            return Evidence::Unchanged;
        }
        if observed.is_none() {
            return Evidence::Unconfirmed;
        }
        match self
            .ax
            .validate_activation(snapshot, opened.window_id)
            .await
        {
            Ok(()) => Evidence::Unchanged,
            // The surfaces were compared before this refusal.
            Err(error) if error.code == BackendErrorCode::ActionRequiresPhysicalInput.as_str() => {
                Evidence::Unchanged
            }
            Err(error) if error.code == BackendErrorCode::SnapshotStale.as_str() => {
                Evidence::Changed
            }
            Err(_) => Evidence::Unconfirmed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[tokio::test]
    async fn a_refusal_before_any_possible_write_does_not_create_a_pending_effect() {
        use sky_cua_platform::backend::DesktopBackend;
        use sky_cua_platform::model::{ActionName, ActionRequest};

        let backend = MacosDesktopBackend::new();
        let owner = process_generation(std::process::id()).unwrap();
        let request = ActionRequest {
            action: ActionName::Click,
            appshot_id: None,
            snapshot_id: None,
            element_index: None,
            arguments: serde_json::json!({"background_only": true}),
            resolved_element: None,
            resolved_target_element: None,
            resolved_capture: None,
            resolved_focused_app: Some(
                serde_json::from_value(serde_json::json!({
                    "app_id": "test", "name": "test", "pid": owner.pid
                }))
                .unwrap(),
            ),
            environment: None,
        };
        // A missing window fails before the background route can send anything.
        let error = backend
            .execute_mcp_action(request, Default::default())
            .await
            .unwrap_err();
        assert_eq!(error.code, "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE");
        assert!(
            !backend
                .observations
                .pending(owner, Some(sky_cua_macos_core::clock::now()))
        );
    }

    #[test]
    fn a_grant_that_returns_does_not_restore_its_epoch() {
        let granted = authority(Some(true));
        assert_eq!(authority(None), granted);
        assert_eq!(authority(Some(true)), granted);

        let revoked = authority(Some(false));
        assert_ne!(revoked.epoch, granted.epoch);
        assert_eq!(authority(None), revoked);

        let returned = authority(Some(true));
        assert!(![granted.epoch, revoked.epoch].contains(&returned.epoch));
    }

    #[test]
    fn a_screenshot_of_a_coalesced_state_never_matches_steady_endpoints() {
        let matched = |repaint| {
            Some(preview::Match {
                repaint,
                presented: at(1),
            })
        };
        let steady = (4, 9);
        assert_eq!(
            image_evidence(steady, Some(steady), matched(steady)),
            Evidence::Unchanged
        );
        // The stream reported no repaint, but the image equals no frame.
        assert_eq!(
            image_evidence(steady, Some(steady), None),
            Evidence::Unconfirmed
        );
        // It equals a frame from before or after the read.
        for other in [(4, 8), (4, 10), (3, 9)] {
            assert_eq!(
                image_evidence(steady, Some(steady), matched(other)),
                Evidence::Unconfirmed
            );
        }
        assert_eq!(
            image_evidence(steady, Some((4, 11)), matched(steady)),
            Evidence::Changed
        );
        assert_eq!(
            image_evidence(steady, None, matched(steady)),
            Evidence::Unconfirmed
        );
    }

    #[test]
    fn reads_are_bounded_and_released_by_snapshot() {
        let observations = Observations::default();
        for index in 0..READS + 2 {
            observations.record(&index.to_string(), None, None);
        }
        assert!(observations.remove("0").is_none());
        assert!(observations.remove("2").is_some());
        assert!(observations.remove("2").is_none());
        assert_eq!(lock(&observations.reads).len(), READS - 1);
    }

    fn raise(window: &str) -> DiagnosticEntry {
        DiagnosticEntry {
            code: "WindowOrderChanged".into(),
            message: window.into(),
            details: None,
        }
    }

    #[test]
    fn a_dropped_read_is_released_and_a_published_one_is_kept() {
        let backend = MacosDesktopBackend::new();
        for kept in [false, true] {
            backend.order.restore(vec![raise("first")]);
            backend.observations.record("read", None, None);
            let read = backend.provisional("read");
            assert_eq!(backend.raises("read"), [raise("first")]);
            assert!(backend.order.take().is_empty());
            backend.order.restore(vec![raise("second")]);
            if kept {
                read.keep();
            } else {
                drop(read);
            }
            assert_eq!(backend.observations.remove("read").is_some(), kept);
            let pending = backend.order.take();
            if kept {
                assert_eq!(pending, [raise("second")]);
            } else {
                assert_eq!(pending, [raise("first"), raise("second")]);
            }
        }
    }
}
