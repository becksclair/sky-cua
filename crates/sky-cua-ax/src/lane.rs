//! Per-process AX worker lanes.
//!
//! Each target process gets one dedicated OS thread, created on first use and
//! exiting after `IDLE_EXIT` without work. Jobs arrive over a channel and
//! answer through a tokio oneshot, so the async side never blocks. A lane
//! stuck in a hung application is abandoned by removing it from the map: the
//! next request for that process gets a fresh lane, and the abandoned thread
//! exits once its in-flight call returns (bounded by the AX messaging
//! timeout).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use tokio::sync::{Semaphore, oneshot};

use super::element::AxElement;

/// Per-message AX timeout, applied process-wide (system-wide element) and on
/// every application element.
///
/// A responsive application answers a batched attribute read in well under
/// 10 ms; one that needs a full second for a single message is busy on its
/// main thread and effectively hung for interactive use. One second is also
/// well inside the default 2.5 s tree budget, so a hung application costs
/// the walk at most one message before it returns the partial tree with
/// `timed_out`, and it bounds how long an abandoned lane lingers. The macOS
/// default (6 s) would let a single stuck message outlive the whole budget.
pub(crate) const MESSAGING_TIMEOUT: Duration = Duration::from_secs(1);

/// How long past the caller's deadline the async side waits for a lane: one
/// in-flight message may start just before the deadline and run for the full
/// messaging timeout, plus scheduling slack.
pub(crate) const DEADLINE_GRACE: Duration = Duration::from_millis(1_250);

/// An idle lane's thread exits after this long; recreating one is a thread
/// spawn (tens of microseconds).
#[cfg(not(test))]
const IDLE_EXIT: Duration = Duration::from_secs(30);
#[cfg(test)]
const IDLE_EXIT: Duration = Duration::from_millis(100);

pub(super) const PRESS_RUNNING: u8 = 0;
pub(super) const PRESS_OK: u8 = 1;
pub(super) const PRESS_ERR: u8 = 2;

pub(super) struct PendingPress {
    handle: std::thread::JoinHandle<()>,
    status: Arc<AtomicU8>,
}

/// State a lane job runs against.
pub(crate) struct LaneContext {
    pub pid: i32,
    /// The application element, with `MESSAGING_TIMEOUT` set.
    pub app: AxElement,
    pub(super) tracker: std::cell::RefCell<Option<super::revision::Tracker>>,
    /// The subscription of one observation read in progress.
    pub(super) watch: std::cell::RefCell<Option<super::fence::Watch>>,
    /// In-flight `AXPress` calls from an active sequence whose effects have
    /// already been verified; drained before the sequence ends or any other
    /// lane job runs.
    pending_presses: std::cell::RefCell<Vec<PendingPress>>,
    /// Sticky failure latch set when an unrelated lane job (e.g. a background
    /// preview probe) drains a failing or panicking press before the owning
    /// sequence reaps or drains it.
    pending_press_failed: std::cell::Cell<bool>,
}

impl LaneContext {
    pub(super) fn push_pending_press(
        &self,
        handle: std::thread::JoinHandle<()>,
        status: Arc<AtomicU8>,
    ) {
        self.pending_presses
            .borrow_mut()
            .push(PendingPress { handle, status });
    }

    /// Drains any pending presses on behalf of an unrelated lane job (`run` or
    /// `probe`) while preserving any late error or panic in the sticky latch
    /// for the owning sequence's next `reap_finished_presses` or
    /// `drain_pending_presses` call.
    fn drain_and_latch_pending_presses(&self) {
        let handles = std::mem::take(&mut *self.pending_presses.borrow_mut());
        for entry in handles {
            if entry.handle.join().is_err() || entry.status.load(Ordering::Acquire) != PRESS_OK {
                self.pending_press_failed.set(true);
            }
        }
    }

    /// Reap any already-completed press threads without blocking. If an
    /// earlier press returned an error, drain the rest and report failure.
    pub(super) fn reap_finished_presses(&self) -> Result<(), super::element::AxErr> {
        let pending = std::mem::take(&mut *self.pending_presses.borrow_mut());
        let mut still_running = Vec::new();
        let mut failed = self.pending_press_failed.take();
        for entry in pending {
            match entry.status.load(Ordering::Acquire) {
                PRESS_OK => {
                    if entry.handle.join().is_err() {
                        failed = true;
                    }
                }
                PRESS_ERR => {
                    let _ = entry.handle.join();
                    failed = true;
                }
                _ if entry.handle.is_finished() => {
                    if entry.handle.join().is_err()
                        || entry.status.load(Ordering::Acquire) != PRESS_OK
                    {
                        failed = true;
                    }
                }
                _ => still_running.push(entry),
            }
        }
        if failed {
            for entry in still_running {
                let _ = entry.handle.join();
            }
            return Err(super::element::AxErr::FAILURE);
        }
        *self.pending_presses.borrow_mut() = still_running;
        Ok(())
    }

    pub(super) fn drain_pending_presses(&self) -> Result<(), super::element::AxErr> {
        let handles = std::mem::take(&mut *self.pending_presses.borrow_mut());
        let mut failed = self.pending_press_failed.take();
        for entry in handles {
            if entry.handle.join().is_err() || entry.status.load(Ordering::Acquire) != PRESS_OK {
                failed = true;
            }
        }
        if failed {
            Err(super::element::AxErr::FAILURE)
        } else {
            Ok(())
        }
    }
}

/// Lets a running job see that its caller has stopped waiting for it.
///
/// Abandoning a lane only detaches it; a job already running keeps going
/// until its current AX message returns. A job consults its guard before
/// every write to the application, so an expired request cannot raise a
/// window, press a control, or set a value after its caller has moved on.
pub(crate) struct JobGuard<'a> {
    abandoned: &'a (dyn Fn() -> bool + 'a),
    turn: Option<sky_cua_macos_core::turn::Turn>,
}

impl JobGuard<'_> {
    pub(super) fn requires_snapshot_frame(&self) -> bool {
        self.turn
            .as_ref()
            .is_some_and(|turn| turn.js || turn.background_only)
    }

    #[must_use]
    pub(crate) fn is_abandoned(&self) -> bool {
        (self.abandoned)()
            || self
                .turn
                .as_ref()
                .is_some_and(sky_cua_macos_core::turn::Turn::cancelled)
    }

    pub(crate) fn begin_write(&self) -> Result<(), BackendError> {
        self.ensure_wanted()?;
        if let Some(turn) = &self.turn {
            turn.begin_write()?;
        }
        Ok(())
    }

    /// Call after reading back what the last write changed. An
    /// acknowledgement is not a readback.
    pub(super) fn confirm_effect(&self) {
        if let Some(turn) = &self.turn {
            turn.confirm_effect();
        }
    }

    /// Fails when the caller has stopped waiting. Call before each AX write.
    pub(crate) fn ensure_wanted(&self) -> Result<(), BackendError> {
        if self.is_abandoned() {
            return Err(BackendError::new(
                BackendErrorCode::DesktopRequestDeadlineExceeded,
                "the macOS Accessibility request expired before this write; nothing further was sent",
            ));
        }
        Ok(())
    }
}

type Job = Box<dyn FnOnce(&LaneContext) + Send + 'static>;

enum Admission {
    Ordinary,
    Preview,
}

struct LaneEntry {
    id: u64,
    sender: mpsc::Sender<Job>,
    previews: Arc<Semaphore>,
}

#[derive(Default)]
struct LaneMap {
    lanes: Mutex<HashMap<i32, LaneEntry>>,
    next_id: AtomicU64,
}

/// The set of live lanes. Cheap to clone.
#[derive(Clone, Default)]
pub(crate) struct Lanes {
    map: Arc<LaneMap>,
}

impl std::fmt::Debug for Lanes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.map.lanes.lock().map(|lanes| lanes.len()).unwrap_or(0);
        f.debug_struct("Lanes").field("live", &count).finish()
    }
}

impl Lanes {
    /// Queue time counts against validation. An AX read already in flight
    /// may finish during grace, but its result can never authorize input.
    pub(super) async fn run_validation<T, F>(
        &self,
        pid: i32,
        deadline: Instant,
        grace: Duration,
        job: F,
    ) -> Result<T, BackendError>
    where
        T: Send + 'static,
        F: FnOnce(&LaneContext, &JobGuard<'_>) -> Result<T, BackendError> + Send + 'static,
    {
        let wait = deadline.saturating_duration_since(Instant::now());
        let result = self
            .run(pid, wait + grace, move |context, guard| {
                let expired = || guard.is_abandoned() || Instant::now() >= deadline;
                let validation = JobGuard {
                    abandoned: &expired,
                    turn: guard.turn.clone(),
                };
                validation.ensure_wanted()?;
                let result = job(context, &validation);
                validation.ensure_wanted()?;
                result
            })
            .await?;
        if Instant::now() >= deadline {
            return Err(BackendError::new(
                BackendErrorCode::DesktopRequestDeadlineExceeded,
                "the macOS Accessibility validation expired before input was sent",
            ));
        }
        Ok(result)
    }

    /// Runs `job` on the lane for `pid` and waits up to `wait` for its answer
    /// without blocking the calling task's thread. On expiry the lane is
    /// abandoned and the request fails with `DesktopRequestDeadlineExceeded`.
    /// Dropping the returned future abandons the lane the same way, so a
    /// cancelled request never leaves the next one for that process queued
    /// behind its job.
    pub(crate) async fn run<T, F>(
        &self,
        pid: i32,
        wait: Duration,
        job: F,
    ) -> Result<T, BackendError>
    where
        T: Send + 'static,
        F: FnOnce(&LaneContext, &JobGuard<'_>) -> Result<T, BackendError> + Send + 'static,
    {
        let (sender, mut receiver) = oneshot::channel();
        let turn = sky_cua_macos_core::turn::Turn::current();
        let lane_id = self.submit(
            pid,
            Admission::Ordinary,
            Box::new(move |context| {
                // The caller gave up (deadline or cancellation): skip the IPC.
                if sender.is_closed()
                    || turn
                        .as_ref()
                        .is_some_and(sky_cua_macos_core::turn::Turn::cancelled)
                {
                    return;
                }
                context.drain_and_latch_pending_presses();
                let result = {
                    let abandoned = || sender.is_closed();
                    job(
                        context,
                        &JobGuard {
                            abandoned: &abandoned,
                            turn,
                        },
                    )
                };
                let _ = sender.send(result);
            }),
        )?;
        // Armed until the job answers: expiry, a lane panic, and a dropped
        // future all leave the lane detached.
        let mut detach = AbandonOnDrop {
            lanes: self,
            pid,
            lane_id,
            armed: true,
        };
        match tokio::time::timeout(wait, &mut receiver).await {
            Ok(Ok(result)) => {
                detach.armed = false;
                result
            }
            Ok(Err(_)) => {
                // The job was dropped without answering: the lane thread
                // panicked, and the next request gets a fresh lane.
                Err(BackendError::new(
                    BackendErrorCode::Internal,
                    format!("the macOS Accessibility lane for pid {pid} exited without answering"),
                ))
            }
            Err(_) => {
                // Close before returning so a job that is still running sees
                // the expiry at its next guard check, and before the caller
                // inspects any state the job publishes.
                receiver.close();
                Err(BackendError::new(
                    BackendErrorCode::DesktopRequestDeadlineExceeded,
                    format!(
                        "pid {pid} did not answer macOS Accessibility within {} ms; its lane was abandoned and the next request starts a fresh one",
                        wait.as_millis()
                    ),
                ))
            }
        }
    }

    /// Expire a queued verification job, but drain a job that won admission.
    /// Returning while AXPerformAction is still in flight could let a second
    /// writer overlap the first one. No late read can establish success.
    pub(super) async fn run_effect<T, F>(
        &self,
        pid: i32,
        deadline: Instant,
        job: F,
    ) -> Result<T, BackendError>
    where
        T: Send + 'static,
        F: FnOnce(&LaneContext, &JobGuard<'_>) -> Result<T, BackendError> + Send + 'static,
    {
        let turn = sky_cua_macos_core::turn::Turn::current();
        let cancellation = turn
            .as_ref()
            .map(|t| t.cancellation.clone())
            .unwrap_or_default();
        let (sender, mut receiver) = oneshot::channel();
        let claimed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let running = claimed.clone();
        self.submit(
            pid,
            Admission::Ordinary,
            Box::new(move |context| {
                if running.swap(true, Ordering::SeqCst) {
                    return;
                }
                let result = {
                    let expired = || sender.is_closed() || Instant::now() >= deadline;
                    let guard = JobGuard {
                        abandoned: &expired,
                        turn,
                    };
                    guard.ensure_wanted().and_then(|()| job(context, &guard))
                };
                let _ = sender.send(result);
            }),
        )?;
        let result = tokio::select! {
            result = &mut receiver => Some(result),
            () = tokio::time::sleep_until(deadline.into()) => None,
            () = cancellation.cancelled() => None,
        };
        match result {
            Some(reply) => reply,
            None if claimed.swap(true, Ordering::SeqCst) => receiver.await,
            None => {
                return Err(BackendError::new(
                    BackendErrorCode::DesktopRequestDeadlineExceeded,
                    "Effect request stopped before AX lane admission",
                ));
            }
        }
        .map_err(|_| BackendError::new(BackendErrorCode::Internal, "AX effect lane exited"))?
    }

    /// One cancellable preview inspection. Dropping this waiter must not
    /// detach the lane (it might still be running an unrelated action).
    pub(super) async fn probe<T, F>(&self, pid: i32, job: F) -> Result<T, BackendError>
    where
        T: Send + 'static,
        F: FnOnce(&LaneContext, &JobGuard<'_>) -> Result<T, BackendError> + Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        self.submit(
            pid,
            Admission::Preview,
            Box::new(move |context| {
                if !sender.is_closed() {
                    context.drain_and_latch_pending_presses();
                    let guard = JobGuard {
                        abandoned: &|| sender.is_closed(),
                        turn: None,
                    };
                    let result = job(context, &guard);
                    let _ = sender.send(result);
                }
            }),
        )?;
        receiver.await.map_err(|_| {
            BackendError::new(
                BackendErrorCode::Internal,
                "the preview inspection did not answer",
            )
        })?
    }

    fn submit(&self, pid: i32, admission: Admission, job: Job) -> Result<u64, BackendError> {
        let mut lanes = self.map.lanes.lock().map_err(|_| poisoned())?;
        let previews = lanes.get(&pid).map_or_else(
            || Arc::new(Semaphore::new(2)),
            |entry| entry.previews.clone(),
        );
        let job: Job = match admission {
            Admission::Ordinary => job,
            Admission::Preview => {
                // A cancelled caller can release its stream permit long before
                // the worker drains the queue. Charge the job until it drops.
                let permit = previews.clone().try_acquire_owned().map_err(|_| {
                    BackendError::new(
                        BackendErrorCode::DesktopRequestDeadlineExceeded,
                        "the preview inspection queue is full",
                    )
                })?;
                Box::new(move |context| {
                    let _permit = permit;
                    job(context);
                })
            }
        };
        if let Some(entry) = lanes.get(&pid) {
            match entry.sender.send(job) {
                Ok(()) => return Ok(entry.id),
                // The lane thread is gone (it panicked); replace it.
                Err(mpsc::SendError(job)) => {
                    lanes.remove(&pid);
                    return self.spawn(&mut lanes, pid, job, previews);
                }
            }
        }
        self.spawn(&mut lanes, pid, job, previews)
    }

    fn spawn(
        &self,
        lanes: &mut HashMap<i32, LaneEntry>,
        pid: i32,
        job: Job,
        previews: Arc<Semaphore>,
    ) -> Result<u64, BackendError> {
        let id = self.map.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel::<Job>();
        sender.send(job).map_err(|_| poisoned())?;
        let map = Arc::clone(&self.map);
        std::thread::Builder::new()
            .name(format!("sky-cua-ax-{pid}"))
            .spawn(move || lane_main(&map, pid, id, &receiver))
            .map_err(|error| {
                BackendError::new(
                    BackendErrorCode::Internal,
                    format!("failed to start a macOS Accessibility lane for pid {pid}: {error}"),
                )
            })?;
        lanes.insert(
            pid,
            LaneEntry {
                id,
                sender,
                previews,
            },
        );
        Ok(id)
    }

    /// Drains any pending sequence press handles on `pid`'s live lane without
    /// spawning a new lane, timing out, or abandoning an in-flight write.
    pub(crate) async fn drain_pending_presses(&self, pid: i32) -> Result<(), BackendError> {
        let receiver = {
            let mut lanes = self.map.lanes.lock().map_err(|_| poisoned())?;
            let Some(entry) = lanes.get(&pid) else {
                return Ok(());
            };
            let (sender, receiver) = tokio::sync::oneshot::channel();
            let job: Job = Box::new(move |context| {
                let result = context.drain_pending_presses().map_err(|_| {
                    BackendError::new(
                        BackendErrorCode::CuaActionOutcomeUnknown,
                        "macOS press call failed after verification; observe again",
                    )
                });
                let _ = sender.send(result);
            });
            match entry.sender.send(job) {
                Ok(()) => receiver,
                Err(_) => {
                    lanes.remove(&pid);
                    return Err(BackendError::new(
                        BackendErrorCode::CuaActionOutcomeUnknown,
                        "macOS Accessibility lane exited while draining presses; observe again",
                    ));
                }
            }
        };
        match receiver.await {
            Ok(result) => result,
            Err(_) => Err(BackendError::new(
                BackendErrorCode::CuaActionOutcomeUnknown,
                "macOS Accessibility lane exited while draining presses; observe again",
            )),
        }
    }

    /// Detaches lane `id` of `pid` if it is still the current one.
    pub(crate) fn abandon(&self, pid: i32, id: u64) {
        if let Ok(mut lanes) = self.map.lanes.lock()
            && lanes.get(&pid).is_some_and(|entry| entry.id == id)
        {
            lanes.remove(&pid);
        }
    }

    /// Detaches every lane; each thread exits after its in-flight job.
    pub(crate) fn clear(&self) {
        if let Ok(mut lanes) = self.map.lanes.lock() {
            lanes.clear();
        }
    }

    #[cfg(test)]
    pub(crate) fn live(&self) -> usize {
        self.map.lanes.lock().map(|lanes| lanes.len()).unwrap_or(0)
    }
}

/// Detaches a lane when [`Lanes::run`] ends without an answer.
struct AbandonOnDrop<'a> {
    lanes: &'a Lanes,
    pid: i32,
    lane_id: u64,
    armed: bool,
}

impl Drop for AbandonOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.lanes.abandon(self.pid, self.lane_id);
        }
    }
}

fn poisoned() -> BackendError {
    BackendError::new(
        BackendErrorCode::Internal,
        "the macOS Accessibility lane map is poisoned",
    )
}

static GLOBAL_TIMEOUT: Once = Once::new();

fn lane_main(map: &LaneMap, pid: i32, id: u64, receiver: &mpsc::Receiver<Job>) {
    // Per the AX headers, a timeout set on one element reference applies to
    // that reference only; element references copied out of the tree carry
    // none and fall back to the process-wide value set on the system-wide
    // element. Setting both bounds every message this crate sends.
    GLOBAL_TIMEOUT.call_once(|| {
        let _ = AxElement::system_wide().set_messaging_timeout(MESSAGING_TIMEOUT.as_secs_f32());
    });
    let app = AxElement::application(pid);
    let _ = app.set_messaging_timeout(MESSAGING_TIMEOUT.as_secs_f32());
    let context = LaneContext {
        pid,
        app,
        tracker: Default::default(),
        watch: Default::default(),
        pending_presses: Default::default(),
        pending_press_failed: Default::default(),
    };
    let mut last_pump = std::time::Instant::now();
    loop {
        // Housekeeping also runs on a busy lane. Unrelated jobs must not
        // prolong the observer or leave revoked handles alive indefinitely.
        if last_pump.elapsed() >= Duration::from_millis(250) {
            let mut tracker = context.tracker.borrow_mut();
            if tracker.as_ref().is_some_and(|t| t.expired()) {
                *tracker = None;
            } else if let Some(t) = tracker.as_ref() {
                t.pump();
            }
            context.watch.borrow_mut().take_if(|watch| watch.expired());
            last_pump = std::time::Instant::now();
        }
        let watching = context.tracker.borrow().is_some();
        let has_pending_presses =
            !context.pending_presses.borrow().is_empty() || context.pending_press_failed.get();
        let wait = if watching || has_pending_presses {
            Duration::from_millis(250)
        } else {
            IDLE_EXIT
        };
        match receiver.recv_timeout(wait) {
            Ok(job) => job(&context),
            Err(RecvTimeoutError::Disconnected) => {
                let _ = context.drain_pending_presses();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {
                if watching || has_pending_presses {
                    continue;
                }
                let _ = context.drain_pending_presses();
                // Senders only send while holding the map lock, so checking
                // the queue and removing ourselves under the same lock cannot
                // lose a job.
                let Ok(mut lanes) = map.lanes.lock() else {
                    return;
                };
                match receiver.try_recv() {
                    Ok(job) => {
                        drop(lanes);
                        job(&context);
                    }
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => {
                        if lanes.get(&pid).is_some_and(|entry| entry.id == id) {
                            lanes.remove(&pid);
                        }
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn validation_grace_preserves_the_lane_but_never_authorizes_late_input() {
        let lanes = Lanes::default();
        let (started, ready) = oneshot::channel();
        let (unblock, paused) = mpsc::channel();
        let budget = Duration::from_millis(40);
        let slow = lanes.run_validation(
            -107,
            Instant::now() + budget,
            DEADLINE_GRACE,
            move |_, _| {
                started.send(std::thread::current().id()).unwrap();
                paused.recv_timeout(Duration::from_secs(2)).unwrap();
                Ok(())
            },
        );
        let queued = async {
            let first = ready.await.unwrap();
            let late = lanes.run_validation::<(), _>(
                -107,
                Instant::now() + budget,
                DEADLINE_GRACE,
                |_, _| panic!("queued job expired"),
            );
            let release = async {
                tokio::time::sleep(budget * 2).await;
                let _ = unblock.send(());
            };
            let (late, ()) = tokio::join!(late, release);
            assert_eq!(late.unwrap_err().code, "DesktopRequestDeadlineExceeded");
            first
        };
        let (result, first) = tokio::join!(slow, queued);
        assert_eq!(result.unwrap_err().code, "DesktopRequestDeadlineExceeded");
        let next = lanes
            .run(-107, Duration::from_secs(1), |_, _| {
                Ok(std::thread::current().id())
            })
            .await
            .unwrap();
        assert_eq!(next, first);
    }

    #[tokio::test]
    async fn cancelled_probes_stay_bounded_per_lane_without_limiting_actions() {
        use std::{future::poll_fn, task::Poll};
        async fn submit_once<T>(future: impl Future<Output = T>) -> Poll<T> {
            tokio::pin!(future);
            poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
        }
        let lanes = Lanes::default();
        let parked = |pid| {
            let (sender, rx) = mpsc::channel();
            lanes.map.lanes.lock().unwrap().insert(
                pid,
                LaneEntry {
                    id: 1,
                    sender,
                    previews: Arc::new(Semaphore::new(2)),
                },
            );
            rx
        };
        let queue = parked(-431);
        let other = parked(-432);
        for _ in 0..128 {
            let _ = submit_once(lanes.probe(-431, |_, _| Ok(()))).await;
        }
        assert!(
            submit_once(lanes.probe(-432, |_, _| Ok(())))
                .await
                .is_pending()
        );
        assert_eq!(other.try_iter().count(), 1);
        let action = lanes.run(-431, Duration::from_secs(2), |_, _| Ok(()));
        tokio::pin!(action);
        assert!(submit_once(&mut action).await.is_pending());
        let queued: Vec<_> = queue.try_iter().collect();
        assert_eq!(queued.len(), 3, "two probes plus the ordinary action");
        drop(queued);
        assert!(
            submit_once(lanes.probe(-431, |_, _| Ok(())))
                .await
                .is_pending()
        );
        assert_eq!(queue.try_iter().count(), 1);
    }

    #[tokio::test]
    async fn effect_lane_skips_expired_queued_input_and_drains_an_admitted_write() {
        use sky_cua_macos_core::effects::Effects;
        use sky_cua_macos_core::turn::Turn;

        let owner =
            sky_cua_platform::process::darwin::process_generation(std::process::id()).unwrap();
        let app = serde_json::from_value(serde_json::json!({
            "app_id": "test", "name": "test", "pid": owner.pid, "window_handle": "1",
        }))
        .unwrap();
        let [drained_write, queued] = [Effects::default(), Effects::default()];
        let lanes = Lanes::default();
        let (entered, started) = oneshot::channel();
        let (resume, wait) = mpsc::channel();
        let (drained, cleanup) = oneshot::channel();
        let cancel = sky_cua_platform::model::CuaCancellation::new();
        let task = tokio::spawn({
            let lanes = lanes.clone();
            let cancel = cancel.clone();
            let writer = drained_write.writer([Some(&app)]);
            async move {
                Turn::run(
                    cancel,
                    writer,
                    lanes.run_effect(
                        -169,
                        Instant::now() + Duration::from_secs(3),
                        move |_, guard| {
                            guard.begin_write()?;
                            entered.send(()).unwrap();
                            wait.recv_timeout(Duration::from_secs(3)).unwrap();
                            drained.send(()).unwrap();
                            guard.ensure_wanted()
                        },
                    ),
                )
                .await
            }
        });
        started.await.unwrap();
        cancel.cancel();
        let late = Turn::run(
            Default::default(),
            queued.writer([Some(&app)]),
            lanes.run_effect(
                -169,
                Instant::now() + Duration::from_millis(10),
                |_, _| -> Result<(), BackendError> { panic!("expired action reached lane") },
            ),
        )
        .await;
        assert!(late.is_err());
        assert!(!queued.pending(owner, Some(Duration::ZERO)));
        assert!(!task.is_finished());
        resume.send(()).unwrap();
        assert_eq!(
            task.await.unwrap().unwrap_err().code,
            "CuaActionOutcomeUnknown"
        );
        cleanup.await.unwrap();
        // The write may still take effect, even without a preview to show it.
        assert!(drained_write.pending(owner, None));
        lanes
            .run(-169, Duration::from_secs(1), |_, _| Ok(()))
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_stuck_lane_is_abandoned_and_other_processes_are_unaffected() {
        let lanes = Lanes::default();
        let stuck = lanes.clone();
        let slow = tokio::spawn(async move {
            stuck
                .run(-101, Duration::from_millis(50), |_, _| {
                    std::thread::sleep(Duration::from_millis(400));
                    Ok(1)
                })
                .await
        });
        // Another process answers promptly while -101 is stuck.
        let started = Instant::now();
        let other = lanes
            .run(-102, Duration::from_secs(1), |context, _| Ok(context.pid))
            .await
            .unwrap();
        assert_eq!(other, -102);
        assert!(started.elapsed() < Duration::from_millis(300));

        let error = slow.await.unwrap().unwrap_err();
        assert_eq!(error.code, "DesktopRequestDeadlineExceeded");
        // The next request for the stuck pid gets a fresh lane and answers.
        let fresh = lanes
            .run(-101, Duration::from_secs(1), |_, _| Ok(2))
            .await
            .unwrap();
        assert_eq!(fresh, 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_running_job_sees_that_its_caller_stopped_waiting() {
        let lanes = Lanes::default();
        let (observed, observation) = mpsc::channel();
        // The wait leaves the worker thread ample time to start, because a
        // job that starts after its caller gave up is skipped, not run.
        let error = lanes
            .run::<(), _>(-106, Duration::from_millis(500), move |_, guard| {
                assert!(!guard.requires_snapshot_frame());
                let before = guard.is_abandoned();
                // Outlive the caller's wait, as a slow window lookup would.
                wait_until_abandoned(guard);
                let _ = observed.send((before, guard.ensure_wanted().map_err(|error| error.code)));
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, "DesktopRequestDeadlineExceeded");

        let (before, after) = observation
            .recv_timeout(Duration::from_secs(2))
            .expect("the abandoned job still runs to its guard check");
        assert!(!before, "a job whose caller is waiting is wanted");
        assert_eq!(after, Err("DesktopRequestDeadlineExceeded"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dropping_the_caller_detaches_the_lane_and_stops_the_job() {
        let lanes = Lanes::default();
        let (started, has_started) = mpsc::channel();
        let (observed, observation) = mpsc::channel();
        let cancelled = lanes.clone();
        let caller = tokio::spawn(async move {
            cancelled
                .run::<(), _>(-107, Duration::from_secs(30), move |_, guard| {
                    let _ = started.send(());
                    wait_until_abandoned(guard);
                    let _ = observed.send(guard.ensure_wanted().map_err(|error| error.code));
                    Ok(())
                })
                .await
        });
        tokio::task::spawn_blocking(move || has_started.recv_timeout(Duration::from_secs(5)))
            .await
            .unwrap()
            .expect("the job starts");
        assert_eq!(lanes.live(), 1);

        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert_eq!(lanes.live(), 0, "a dropped caller detaches its lane");
        // The next request for that process is not queued behind the job.
        let fresh = lanes
            .run(-107, Duration::from_secs(1), |_, _| Ok(7))
            .await
            .unwrap();
        assert_eq!(fresh, 7);
        assert_eq!(
            observation
                .recv_timeout(Duration::from_secs(5))
                .expect("the cancelled job reaches its guard check"),
            Err("DesktopRequestDeadlineExceeded")
        );
    }

    /// Blocks the lane thread until the job's caller has stopped waiting.
    fn wait_until_abandoned(guard: &JobGuard<'_>) {
        let limit = Instant::now() + Duration::from_secs(10);
        while !guard.is_abandoned() && Instant::now() < limit {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_panicking_job_reports_internal_and_the_lane_is_replaced() {
        let lanes = Lanes::default();
        let error = lanes
            .run::<(), _>(-103, Duration::from_secs(1), |_, _| panic!("boom"))
            .await
            .unwrap_err();
        assert_eq!(error.code, "Internal");
        let value = lanes
            .run(-103, Duration::from_secs(1), |_, _| Ok(3))
            .await
            .unwrap();
        assert_eq!(value, 3);
        lanes.clear();
        assert_eq!(lanes.live(), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn idle_lanes_exit_and_are_recreated_on_demand() {
        let lanes = Lanes::default();
        lanes
            .run(-105, Duration::from_secs(1), |_, _| Ok(()))
            .await
            .unwrap();
        assert_eq!(lanes.live(), 1);
        tokio::time::sleep(IDLE_EXIT * 4).await;
        assert_eq!(lanes.live(), 0);
        let value = lanes
            .run(-105, Duration::from_secs(1), |_, _| Ok(5))
            .await
            .unwrap();
        assert_eq!(value, 5);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn mac_cua_turn_reaches_the_ax_worker_and_stops_before_a_second_write() {
        use sky_cua_macos_core::turn::Turn;
        use sky_cua_platform::model::CuaCancellation;

        for started in [false, true] {
            let token = CuaCancellation::new();
            let cancellation = token.clone();
            let lanes = Lanes::default();
            let (send, received) = std::sync::mpsc::channel();
            let work = lanes.run(-106, Duration::from_secs(2), move |_, guard| {
                assert!(guard.requires_snapshot_frame());
                if started {
                    guard.begin_write()?;
                    send.send(1).unwrap();
                }
                token.cancel();
                guard.begin_write()?;
                send.send(2).unwrap();
                Ok(())
            });
            let result = Turn::run(cancellation, Default::default(), work)
                .await
                .unwrap_err();
            assert_eq!(
                received.try_iter().collect::<Vec<_>>(),
                if started { vec![1] } else { vec![] }
            );
            assert_eq!(
                result.code,
                if started {
                    "CuaActionOutcomeUnknown"
                } else {
                    "InvalidRequest"
                }
            );
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn jobs_for_one_process_run_in_order_on_one_lane() {
        let lanes = Lanes::default();
        let first = lanes.run(-104, Duration::from_secs(1), |_, _| {
            Ok(std::thread::current().id())
        });
        let second = lanes.run(-104, Duration::from_secs(1), |_, _| {
            Ok(std::thread::current().id())
        });
        let (first, second) = tokio::join!(first, second);
        assert_eq!(first.unwrap(), second.unwrap());
        assert_eq!(lanes.live(), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pending_presses_reap_completed_report_errors_and_drain_before_next_lane_job() {
        let lanes = Lanes::default();
        // Draining a pid without a live lane is a no-op and spawns nothing.
        lanes.drain_pending_presses(-199).await.unwrap();
        assert_eq!(lanes.live(), 0);

        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mark_done = Arc::clone(&finished);
        let (release, gate) = mpsc::channel();
        lanes
            .run_effect(
                -199,
                Instant::now() + Duration::from_secs(2),
                move |ctx, _| {
                    // One already-completed press is reaped without blocking on a
                    // still-running peer.
                    let ok_status = Arc::new(AtomicU8::new(PRESS_OK));
                    let ok_handle = std::thread::spawn(|| {});
                    ctx.push_pending_press(ok_handle, ok_status);

                    let slow_status = Arc::new(AtomicU8::new(PRESS_RUNNING));
                    let worker_status = Arc::clone(&slow_status);
                    let slow_handle = std::thread::spawn(move || {
                        let _ = gate.recv_timeout(Duration::from_secs(2));
                        mark_done.store(true, Ordering::SeqCst);
                        worker_status.store(PRESS_OK, Ordering::Release);
                    });
                    ctx.push_pending_press(slow_handle, slow_status);

                    assert!(ctx.reap_finished_presses().is_ok());
                    assert_eq!(ctx.pending_presses.borrow().len(), 1);
                    Ok(())
                },
            )
            .await
            .unwrap();

        assert!(!finished.load(Ordering::SeqCst));
        let drained = Arc::clone(&finished);
        let mut next = std::pin::pin!(lanes.run(-199, Duration::from_secs(2), move |_, _| {
            Ok(drained.load(Ordering::SeqCst))
        }));
        tokio::select! {
            biased;
            _ = &mut next => panic!("subsequent lane job ran while pending press was still in flight"),
            () = tokio::time::sleep(Duration::from_millis(25)) => {}
        }
        release.send(()).unwrap();
        assert!(
            next.await.unwrap(),
            "subsequent lane job must not run until pending presses finish"
        );

        // An errored press causes reap_finished_presses to drain peers and fail.
        let err_reap = lanes
            .run_effect(-199, Instant::now() + Duration::from_secs(2), |ctx, _| {
                let err_status = Arc::new(AtomicU8::new(PRESS_ERR));
                ctx.push_pending_press(std::thread::spawn(|| {}), err_status);
                let peer_status = Arc::new(AtomicU8::new(PRESS_RUNNING));
                let worker = Arc::clone(&peer_status);
                ctx.push_pending_press(
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(5));
                        worker.store(PRESS_OK, Ordering::Release);
                    }),
                    peer_status,
                );
                let failed = ctx.reap_finished_presses().is_err();
                let empty = ctx.pending_presses.borrow().is_empty();
                Ok((failed, empty))
            })
            .await
            .unwrap();
        assert_eq!(err_reap, (true, true));

        // A panicked press leaves PRESS_RUNNING, yet reap_finished_presses
        // catches it immediately via JoinHandle::is_finished and drains peers.
        let panic_reap = lanes
            .run_effect(-199, Instant::now() + Duration::from_secs(2), |ctx, _| {
                let status = Arc::new(AtomicU8::new(PRESS_RUNNING));
                let handle = std::thread::spawn(|| panic!("press panic"));
                while !handle.is_finished() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                ctx.push_pending_press(handle, status);
                let failed = ctx.reap_finished_presses().is_err();
                let empty = ctx.pending_presses.borrow().is_empty();
                Ok((failed, empty))
            })
            .await
            .unwrap();
        assert_eq!(panic_reap, (true, true));

        // A panicked press also fails Lanes::drain_pending_presses with Unknown.
        lanes
            .run_effect(-199, Instant::now() + Duration::from_secs(2), |ctx, _| {
                let status = Arc::new(AtomicU8::new(PRESS_RUNNING));
                ctx.push_pending_press(std::thread::spawn(|| panic!("press panic")), status);
                Ok(())
            })
            .await
            .unwrap();
        let drain_err = lanes.drain_pending_presses(-199).await.unwrap_err();
        assert_eq!(
            drain_err.code,
            BackendErrorCode::CuaActionOutcomeUnknown.as_str()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn drain_pending_presses_waits_past_deadline_grace_without_abandoning_lane() {
        let lanes = Lanes::default();
        let completed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mark_done = Arc::clone(&completed);
        let thread_id = lanes
            .run_effect(
                -198,
                Instant::now() + Duration::from_secs(3),
                move |ctx, _| {
                    let status = Arc::new(AtomicU8::new(PRESS_RUNNING));
                    let worker = Arc::clone(&status);
                    let handle = std::thread::spawn(move || {
                        std::thread::sleep(DEADLINE_GRACE + Duration::from_millis(150));
                        mark_done.store(true, Ordering::SeqCst);
                        worker.store(PRESS_OK, Ordering::Release);
                    });
                    ctx.push_pending_press(handle, status);
                    Ok(std::thread::current().id())
                },
            )
            .await
            .unwrap();

        lanes.drain_pending_presses(-198).await.unwrap();
        assert!(
            completed.load(Ordering::SeqCst),
            "drain_pending_presses must wait until the in-flight press finishes"
        );
        let after = lanes
            .run(-198, Duration::from_secs(1), |_, _| {
                Ok(std::thread::current().id())
            })
            .await
            .unwrap();
        assert_eq!(
            after, thread_id,
            "drain_pending_presses must not abandon the lane when a drain exceeds DEADLINE_GRACE"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn probe_between_steps_preserves_pending_press_failure_for_drain_and_reap() {
        let lanes = Lanes::default();

        // Case 1: PRESS_ERR drained by an intervening background preview probe
        // stays latched until drain_pending_presses consumes it.
        lanes
            .run_effect(-197, Instant::now() + Duration::from_secs(2), |ctx, _| {
                let status = Arc::new(AtomicU8::new(PRESS_RUNNING));
                let worker = Arc::clone(&status);
                ctx.push_pending_press(
                    std::thread::spawn(move || {
                        worker.store(PRESS_ERR, Ordering::Release);
                    }),
                    status,
                );
                Ok(())
            })
            .await
            .unwrap();
        lanes.probe(-197, |_, _| Ok(())).await.unwrap();
        let err = lanes.drain_pending_presses(-197).await.unwrap_err();
        assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
        // Consumed latch does not fail a subsequent clean drain.
        lanes.drain_pending_presses(-197).await.unwrap();

        // Case 2: Panicked press drained by an intervening probe is still
        // surfaced by the next step's reap_finished_presses().
        lanes
            .run_effect(-197, Instant::now() + Duration::from_secs(2), |ctx, _| {
                let status = Arc::new(AtomicU8::new(PRESS_RUNNING));
                ctx.push_pending_press(std::thread::spawn(|| panic!("press panic")), status);
                Ok(())
            })
            .await
            .unwrap();
        lanes.probe(-197, |_, _| Ok(())).await.unwrap();
        let reaped_err = lanes
            .run_effect(-197, Instant::now() + Duration::from_secs(2), |ctx, _| {
                Ok(ctx.reap_finished_presses().is_err())
            })
            .await
            .unwrap();
        assert!(
            reaped_err,
            "intervening probe must not erase a panicked press before reap_finished_presses"
        );
    }
}
