//! Explicit, read-only sharing for one unchanged document. No AppShot,
//! file, display fallback or input authority crosses this boundary.

mod latest;
mod native;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sky_cua_platform::model::{CuaCancellation, RectF};
use sky_cua_platform::process::darwin::{ProcessGeneration, process_generation};
use tokio::sync::{Semaphore, mpsc, oneshot};

use super::sck;
use crate::{MacosDesktopBackend, permissions, windows};
use latest::Latest;
pub use native::Pixels;
use native::{Stream, Surface, now};

static STREAMS: Semaphore = Semaphore::const_new(2);
static GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq)]
pub struct Scope {
    pub owner: ProcessGeneration,
    pub window_id: u32,
    pub bounds: RectF,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Starting,
    Complete,
    Idle,
    Incomplete,
    Stale,
    Blank,
    Suspended,
    Lost,
    Revoked,
    Expired,
    Stopped,
    Busy,
    Unsupported,
}

impl Status {
    pub fn terminal(self) -> bool {
        !matches!(
            self,
            Self::Starting | Self::Complete | Self::Idle | Self::Incomplete | Self::Stale
        )
    }
}

#[derive(Debug, Clone)]
pub struct FrameInfo {
    pub scope: Scope,
    pub generation: u64,
    pub sequence: u64,
    /// WindowServer presentation in the mach_absolute_time domain.
    pub display_time: Duration,
    pub status: Status,
    /// Surface-local content rectangle in points, x/y/width/height.
    pub content_rect: [f64; 4],
    pub scale: f64,
    pub width: usize,
    pub height: usize,
}

impl FrameInfo {
    pub fn age(&self) -> Duration {
        now().saturating_sub(self.display_time)
    }
}

struct Session {
    scope: Scope,
    generation: u64,
    latest: Mutex<Latest<Surface>>,
    received: tokio::sync::Notify,
    revoked: CuaCancellation,
    stop: CuaCancellation,
}

impl Session {
    fn slot(&self) -> std::sync::MutexGuard<'_, Latest<Surface>> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn invalidate(&self, status: Status) {
        self.slot().invalidate(status);
        if status.terminal() {
            self.stop.cancel();
        }
    }

    /// Discard presentations from the pause. Wait at most one freshness
    /// interval for a new frame before rechecking the root, even on idle.
    async fn await_fresh_frame(&self) {
        self.slot().validated_again(now());
        let _ = tokio::time::timeout(latest::MAX_AGE, async {
            loop {
                let frame = self.received.notified();
                if self.slot().status == Status::Complete {
                    break;
                }
                frame.await;
            }
        })
        .await;
    }

    fn check(&self) -> Result<(), Status> {
        if self.revoked.is_cancelled() {
            self.invalidate(Status::Revoked);
        }
        self.slot().check(now())
    }
}

/// Exactly one subscriber per stream. Dropping it disconnects, including
/// when the caller abandons startup. A new share always gets a new generation.
pub struct Preview {
    session: Arc<Session>,
    reads: mpsc::Sender<oneshot::Sender<()>>,
    closed: oneshot::Receiver<Result<(), Status>>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.session.invalidate(Status::Stopped);
    }
}

impl Preview {
    /// Borrow BGRA rows only for this call. No pixel buffer escapes, and a
    /// slow consumer can pin at most one extra surface. Use only a successful
    /// return value: revocation or invalidation discards in-flight work.
    pub async fn read<R>(
        &mut self,
        consume: impl FnOnce(&FrameInfo, Pixels<'_>) -> R,
    ) -> Result<R, Status> {
        self.verify().await?;
        let (frame, revision) = {
            let mut slot = self.session.slot();
            (slot.read(now())?, slot.invalidations)
        };
        let valid = || {
            self.session.check()?;
            if self.session.slot().invalidations != revision || frame.info.age() > latest::MAX_AGE {
                return Err(Status::Stale);
            }
            Ok(())
        };
        let result = frame.surface.with_pixels(|pixels| {
            valid()?;
            Ok(consume(&frame.info, pixels))
        })??;
        // A sheet may have opened or the target may have disappeared while
        // the reader was working. Recheck after releasing the read lock.
        self.verify().await?;
        valid()?;
        Ok(result)
    }

    async fn verify(&self) -> Result<(), Status> {
        self.session.check()?;
        let (tx, rx) = oneshot::channel();
        if self.reads.send(tx).await.is_err() || rx.await.is_err() {
            self.session.check()?;
            return Err(Status::Lost);
        }
        self.session.check()
    }

    /// Accepted frames and superseded/unusable complete frames.
    pub fn counts(&self) -> (u64, u64) {
        let slot = self.session.slot();
        (slot.sequence, slot.dropped)
    }

    /// Invalidate immediately and wait for native capture shutdown.
    pub async fn stop(mut self) -> Result<(), Status> {
        self.session.invalidate(Status::Stopped);
        (&mut self.closed).await.unwrap_or(Err(Status::Lost))
    }
}

impl MacosDesktopBackend {
    /// Internal opt-in only. Supply the process incarnation and geometry the
    /// user shared, and cancel on withdrawal, session loss or local hold.
    pub async fn start_preview(
        &self,
        scope: Scope,
        revoked: CuaCancellation,
    ) -> Result<Preview, Status> {
        let permit = STREAMS.try_acquire().map_err(|_| Status::Busy)?;
        let ax = self.ax.clone();
        let pid = scope.owner.pid as i32;
        let id = scope.window_id;
        if revoked.is_cancelled() {
            return Err(Status::Revoked);
        }
        scope.validate()?;
        let root = tokio::select! {
            biased;
            _ = revoked.cancelled() => return Err(Status::Revoked),
            result = tokio::time::timeout(latest::IDLE_TIMEOUT, ax.preview_root(pid, id)) =>
                result.map_err(|_| Status::Busy)?.map_err(|_| Status::Busy)?.ok_or(Status::Lost)?,
        };
        let request = tokio::select! {
            biased;
            _ = revoked.cancelled() => return Err(Status::Revoked),
            result = sck::fresh_window_request(id, pid) => result.map_err(|_| Status::Lost)?,
        };
        if request.logical_rect != scope.bounds {
            return Err(Status::Lost);
        }
        let session = Arc::new(Session {
            scope,
            generation: GENERATION.fetch_add(1, Ordering::Relaxed),
            latest: Mutex::new(Latest::new(now())),
            received: tokio::sync::Notify::new(),
            revoked,
            stop: CuaCancellation::new(),
        });
        let (reads, mut requests) = mpsc::channel::<oneshot::Sender<()>>(1);
        let (finish, closed) = oneshot::channel();
        let preview = Preview {
            session: session.clone(),
            reads,
            closed,
        };
        let (ready, started) = oneshot::channel();
        let mut stream = Stream::new(request, session.clone(), permit)?;
        tokio::spawn(async move {
            let run = async {
                let inspect = async || {
                    let mut paused = false;
                    loop {
                        // Only one job may be queued, even behind a slow action.
                        let probe = ax.preview_root(pid, id);
                        tokio::pin!(probe);
                        let result = loop {
                            session.check()?;
                            session.scope.validate()?;
                            if let Ok(result) =
                                tokio::time::timeout(Duration::from_millis(300), &mut probe).await
                            {
                                break result;
                            }
                            session.invalidate(Status::Incomplete);
                            paused = true;
                        };
                        session.scope.validate()?;
                        session.check()?;
                        match result {
                            Ok(current) if current.as_ref() != Some(&root) => {
                                return Err(Status::Lost);
                            }
                            Ok(_) if paused => {
                                session.await_fresh_frame().await;
                                paused = false;
                            }
                            Ok(_) => return Ok(()),
                            Err(_) => {
                                session.invalidate(Status::Incomplete);
                                paused = true;
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        }
                    }
                };
                // Publish the reason before dropping a pending reply or startup sender.
                let verify = async || {
                    inspect()
                        .await
                        .inspect_err(|&reason| session.invalidate(reason))
                };
                verify().await?;
                stream.start().await?;
                verify().await?;
                ready.send(()).map_err(|_| Status::Stopped)?;
                loop {
                    let request = tokio::select! {
                        read = requests.recv() => match read { Some(tx) => Some(tx), None => break Ok(Status::Stopped) },
                        _ = tokio::time::sleep(Duration::from_millis(200)) => None,
                    };
                    verify().await?;
                    if let Some(reply) = request {
                        let _ = reply.send(());
                    }
                }
            };
            let reason = tokio::select! {
                biased;
                _ = session.revoked.cancelled() => Status::Revoked,
                _ = session.stop.cancelled() => Status::Stopped,
                result = run => result.unwrap_or_else(|s| s),
            };
            session.invalidate(reason);
            drop(requests);
            let result = stream.stop().await;
            drop(stream);
            let _ = finish.send(result);
        });
        if started.await.is_err() {
            preview.session.check()?;
            return Err(Status::Lost);
        }
        preview.session.check()?;
        Ok(preview)
    }
}

fn access(grants: permissions::PermissionStatus, console_ready: bool) -> Result<(), Status> {
    if !grants.screen_capture || !grants.accessibility {
        return Err(Status::Revoked);
    }
    if !console_ready {
        return Err(Status::Suspended);
    }
    Ok(())
}

impl Scope {
    fn validate(&self) -> Result<(), Status> {
        access(permissions::status(), crate::console::ready())?;
        let b = &self.bounds;
        if process_generation(self.owner.pid) != Some(self.owner)
            || !windows::preview_window_matches(
                self.owner.pid as i32,
                self.window_id,
                [b.x, b.y, b.width, b.height],
            )
        {
            return Err(Status::Lost);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
