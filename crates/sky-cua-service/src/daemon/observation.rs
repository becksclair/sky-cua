//! Brackets one exact-window read with identity and change checks.
//!
//! A read that straddles a change is discarded and repeated within the request
//! deadline. Only reads repeat, never input. A discarded read releases its
//! artifact and native references, so the last valid AppShot stays current.
use sky_cua_platform::effect_trace::{Event as Mark, record};
use sky_cua_platform::model::{
    AppStateSnapshot, ObservationCause, ObservationClose, ObservationConfidence,
    ObservationEvidence as Evidence, ObservationMark, ObservationReuse, ObservationStatus,
    WindowInfo, WindowTarget,
};

use super::appshot::{CaptureArtifactGuard, semantics_complete};
use super::*;
use crate::snapshot_manager::Claim;

const MAX_READS: usize = 3;

/// Native references of a read that has not been published. Dropping it
/// releases them.
pub(super) struct Candidate<'a> {
    backend: &'a dyn DesktopBackend,
    snapshot_id: Option<String>,
}

impl Candidate<'_> {
    pub(super) fn commit(mut self) {
        self.snapshot_id = None;
    }
}

impl Drop for Candidate<'_> {
    fn drop(&mut self) {
        if let Some(id) = &self.snapshot_id {
            self.backend.discard_observation(id);
        }
    }
}

pub(super) struct WindowRead<'a> {
    pub(super) snapshot: AppStateSnapshot,
    pub(super) window: WindowInfo,
    pub(super) ax_read_succeeded: bool,
    pub(super) sources: CaptureArtifactGuard,
    pub(super) candidate: Candidate<'a>,
    /// `None` when the backend cannot check its observations.
    pub(super) observed: Option<(ObservationMark, ObservationStatus)>,
}

enum Attempt<'a> {
    Read(Box<WindowRead<'a>>),
    /// Diagnostics of effects that the discarded read had already consumed.
    Rejected(ObservationCause, Vec<DiagnosticEntry>),
}

impl ServiceDaemon {
    /// Runs inside the request deadline. `deadline` only stops a repeat that
    /// could not finish in time.
    pub(super) async fn observe_window(
        &self,
        target: Option<WindowTarget>,
        include_ax: bool,
        deadline: tokio::time::Instant,
    ) -> Result<WindowRead<'_>, BackendError> {
        let mut rejected = Vec::new();
        let mut carried = Vec::new();
        let mut slowest = Duration::ZERO;
        loop {
            let start = tokio::time::Instant::now();
            // Each read needs its own inventory, so each gets its own scope.
            let attempt = sky_cua_platform::request_scope::scope(Box::pin(
                self.attempt(target.clone(), include_ax),
            ))
            .await?;
            slowest = slowest.max(start.elapsed());
            let can_repeat =
                rejected.len() + 1 < MAX_READS && tokio::time::Instant::now() + slowest <= deadline;

            let (cause, diagnostics) = match attempt {
                Attempt::Rejected(cause, diagnostics) => (cause, diagnostics),
                Attempt::Read(mut read) => {
                    let torn = read.observed.as_ref().and_then(|(_, s)| torn(&s.causes));
                    // An animated window may never hold still. Repeat once.
                    let first = !rejected.iter().any(is_torn);
                    if let Some(cause) = torn.filter(|_| first && can_repeat) {
                        (cause, effects(&read.snapshot))
                    } else {
                        read.snapshot.diagnostics.extend(carried);
                        if let Some((_, status)) = &mut read.observed {
                            status.rejected = rejected;
                            debug!(
                                ?status,
                                reads = status.rejected.len() + 1,
                                "observation checked"
                            );
                        }
                        return Ok(*read);
                    }
                }
            };
            record(0, Mark::Retry);
            debug!(?cause, can_repeat, "observation discarded");
            if !can_repeat {
                return Err(stale(cause));
            }
            rejected.push(cause);
            carried.extend(diagnostics);
        }
    }

    async fn attempt(
        &self,
        target: Option<WindowTarget>,
        include_ax: bool,
    ) -> Result<Attempt<'_>, BackendError> {
        let frontmost = target.is_none();
        let window = self.resolve_appshot_window(target).await?;
        let Some(mark) = self.backend.open_observation(&window).await? else {
            let read = self.read_appshot_window(window, include_ax).await?;
            return Ok(Attempt::Read(Box::new(read)));
        };
        if window
            .bounds
            .as_ref()
            .is_some_and(|bounds| *bounds != mark.frame)
        {
            return Ok(Attempt::Rejected(ObservationCause::WindowChanged, vec![]));
        }

        let mut read = match self.read_appshot_window(window, include_ax).await {
            Ok(read) => read,
            Err(error) => {
                // A change explains the failure, and a repeat may succeed.
                let now = self.backend.sample_observation(&mark).await;
                let replaced = now
                    .as_ref()
                    .is_some_and(|now| now.surfaces != mark.surfaces)
                    .then_some(ObservationCause::AttachmentsChanged);
                return match moved(&mark, now.as_ref()).or(replaced) {
                    Some(cause) => Ok(Attempt::Rejected(cause, vec![])),
                    None => Err(error),
                };
            }
        };
        let start = tokio::time::Instant::now();
        let close = self.backend.close_observation(&read.snapshot, &mark).await;
        debug!(elapsed = ?start.elapsed(), ?close, "observation closed");

        let semantics = if !read.ax_read_succeeded {
            Some(ObservationCause::SemanticsUnavailable)
        } else if !semantics_complete(&read.snapshot.diagnostics) {
            Some(ObservationCause::SemanticsPartial)
        } else {
            None
        };
        match judge(&mark, &close, frontmost, semantics) {
            Err(cause) => Ok(Attempt::Rejected(cause, effects(&read.snapshot))),
            Ok(causes) => {
                let status = ObservationStatus {
                    confidence: if causes.is_empty() {
                        ObservationConfidence::Verified
                    } else {
                        ObservationConfidence::Unverified
                    },
                    reuse: if mark.authority.accessibility {
                        ObservationReuse::Revalidate
                    } else {
                        ObservationReuse::ReadOnly
                    },
                    causes,
                    rejected: vec![],
                };
                read.observed = Some((mark, status));
                Ok(Attempt::Read(Box::new(read)))
            }
        }
    }

    pub(super) fn candidate(&self, snapshot: &AppStateSnapshot) -> Candidate<'_> {
        Candidate {
            backend: self.backend.as_ref(),
            snapshot_id: Some(snapshot.snapshot_id.clone()),
        }
    }

    /// Call with the desktop lane held, before every input that uses this
    /// snapshot. It proves only that the observation's owner, authority and
    /// displays still hold. The backend still checks the exact target.
    pub(super) async fn check_observation(&self, snapshot_id: &str) -> Result<(), BackendError> {
        let claim = self.snapshots.lock().await.claim(snapshot_id);
        match claim {
            Claim::Unscoped => Ok(()),
            Claim::Missing => Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "the AppShot's observation is no longer held; observe the window again",
            )),
            Claim::Observed(mark, reuse) => {
                let now = self.backend.sample_observation(&mark).await;
                if let Some(cause) = mark.lost(now.as_ref()) {
                    return Err(stale(cause));
                }
                match reuse {
                    ObservationReuse::Revalidate => Ok(()),
                    ObservationReuse::ReadOnly => Err(BackendError::new(
                        BackendErrorCode::PermissionRequired,
                        "the AppShot was taken without Accessibility and supports no input",
                    )),
                }
            }
        }
    }
}

pub(super) fn stale(cause: ObservationCause) -> BackendError {
    let cause = serde_json::to_value(cause).unwrap_or_default();
    BackendError::new(
        BackendErrorCode::SnapshotStale,
        format!(
            "the window did not stay the same for an AppShot ({}); observe it again",
            cause.as_str().unwrap_or("unknown")
        ),
    )
}

fn moved(mark: &ObservationMark, now: Option<&ObservationMark>) -> Option<ObservationCause> {
    mark.lost(now).or_else(|| {
        now.is_some_and(|now| now.frame != mark.frame)
            .then_some(ObservationCause::WindowChanged)
    })
}

fn is_torn(cause: &ObservationCause) -> bool {
    matches!(
        cause,
        ObservationCause::FrameChanged | ObservationCause::SemanticsChanged
    )
}

pub(super) fn torn(causes: &[ObservationCause]) -> Option<ObservationCause> {
    causes.iter().copied().find(is_torn)
}

/// A read reports a raised window once. Keep that report if the read is
/// discarded.
fn effects(snapshot: &AppStateSnapshot) -> Vec<DiagnosticEntry> {
    snapshot
        .diagnostics
        .iter()
        .filter(|entry| entry.code == "WindowOrderChanged")
        .cloned()
        .collect()
}

/// `Err` means the read no longer describes one window. `Ok` lists what is
/// missing from a verified observation.
fn judge(
    mark: &ObservationMark,
    close: &ObservationClose,
    frontmost: bool,
    semantics: Option<ObservationCause>,
) -> Result<Vec<ObservationCause>, ObservationCause> {
    if let Some(cause) = moved(mark, close.now.as_ref()) {
        return Err(cause);
    }
    let mut causes = Vec::new();
    match close.attachments {
        Evidence::Changed => return Err(ObservationCause::AttachmentsChanged),
        Evidence::Unchanged => {}
        Evidence::Unconfirmed | Evidence::Missing => {
            causes.push(ObservationCause::AttachmentsUnconfirmed);
        }
    }
    if close
        .now
        .as_ref()
        .is_some_and(|now| now.focused != mark.focused)
    {
        if frontmost {
            return Err(ObservationCause::FocusChanged);
        }
        causes.push(ObservationCause::FocusChanged);
    }
    causes.extend(match close.pixels {
        Evidence::Unchanged => None,
        Evidence::Changed => Some(ObservationCause::FrameChanged),
        Evidence::Unconfirmed => Some(ObservationCause::FrameUnconfirmed),
        Evidence::Missing => Some(ObservationCause::FrameFenceUnavailable),
    });
    if close.effect_pending {
        causes.push(ObservationCause::EffectUnconfirmed);
    }
    causes.extend(match close.semantics {
        Evidence::Changed => Some(ObservationCause::SemanticsChanged),
        _ if semantics.is_some() => semantics,
        Evidence::Unchanged => None,
        Evidence::Unconfirmed | Evidence::Missing => Some(ObservationCause::SemanticsUnconfirmed),
    });
    Ok(causes)
}
