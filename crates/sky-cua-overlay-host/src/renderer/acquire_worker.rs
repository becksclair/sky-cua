//! Frame acquisition on a thread of its own.
//!
//! On macOS, acquiring a frame (`CAMetalLayer nextDrawable`) blocks for about
//! a second when the window server has stopped compositing a panel before
//! AppKit reports it occluded, as when an opaque cover appears. The host runs
//! its socket and run loop on the main thread, so it acquires here instead
//! and waits only a bounded time for the result. A frame whose acquire is
//! still running is skipped; the host does not advance its motion driver for
//! it.
//!
//! While an acquire runs, the thread that draws must make no wgpu call on the
//! device: the acquire holds the device's fence, which configuring,
//! submitting and presenting all wait for. [`AcquireWorker::settle`] says
//! whether that is the case.

use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};

use super::wgpu::{AcquireTarget, AcquiredFrame, acquire_frames};

/// How long dropping the worker waits for an acquire still running, so the
/// surfaces it holds are released before the host releases their windows.
const DRAIN_ON_DROP: Duration = Duration::from_secs(2);

struct Job {
    device: ::wgpu::Device,
    targets: Vec<AcquireTarget>,
}

type JobResult = Result<Vec<AcquiredFrame>>;

#[derive(Debug)]
pub struct AcquireWorker {
    jobs: Option<Sender<Job>>,
    results: Receiver<JobResult>,
    in_flight: bool,
}

/// What [`AcquireWorker::acquire`] produced within its wait.
pub enum Acquired {
    /// The acquire finished: the frames it got, possibly none.
    Frames(Vec<AcquiredFrame>),
    /// The acquire is still running and the frame is skipped.
    Pending,
}

impl AcquireWorker {
    pub fn spawn() -> Result<Self> {
        let (jobs, job_rx) = mpsc::channel::<Job>();
        let (result_tx, results) = mpsc::channel::<JobResult>();
        thread::Builder::new()
            .name("sky-cua-overlay-acquire".to_string())
            .spawn(move || {
                while let Ok(Job { device, targets }) = job_rx.recv() {
                    let result = with_autorelease_pool(|| acquire_frames(&device, &targets));
                    // Release the surfaces before reporting, so a host that
                    // has seen the result can let their windows go.
                    drop(targets);
                    if result_tx.send(result).is_err() {
                        break;
                    }
                }
            })
            .context("failed to start the overlay frame-acquire thread")?;
        Ok(Self {
            jobs: Some(jobs),
            results,
            in_flight: false,
        })
    }

    /// Whether an earlier acquire is still running, so no wgpu call may be
    /// made on the device. A result that arrived after its frame gave up on
    /// it is discarded: the frame it was for has passed.
    pub fn settle(&mut self) -> bool {
        if self.in_flight {
            match self.results.try_recv() {
                Ok(_late) => self.in_flight = false,
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.in_flight = false,
            }
        }
        self.in_flight
    }

    /// Acquires the targets' frames on the worker, waiting at most `wait`.
    /// Call only after [`Self::settle`] returned `false`.
    pub fn acquire(
        &mut self,
        device: &::wgpu::Device,
        targets: Vec<AcquireTarget>,
        wait: Duration,
    ) -> Result<Acquired> {
        debug_assert!(!self.in_flight, "an acquire is already running");
        let jobs = self
            .jobs
            .as_ref()
            .ok_or_else(|| anyhow!("the overlay frame-acquire thread has stopped"))?;
        jobs.send(Job {
            device: device.clone(),
            targets,
        })
        .map_err(|_| anyhow!("the overlay frame-acquire thread has stopped"))?;
        self.in_flight = true;
        match self.results.recv_timeout(wait) {
            Ok(result) => {
                self.in_flight = false;
                result.map(Acquired::Frames)
            }
            Err(RecvTimeoutError::Timeout) => Ok(Acquired::Pending),
            Err(RecvTimeoutError::Disconnected) => {
                self.in_flight = false;
                Err(anyhow!("the overlay frame-acquire thread has stopped"))
            }
        }
    }

    /// Waits up to `timeout` for a running acquire to finish and discards its
    /// result. Returns whether the worker is idle.
    pub fn wait_idle(&mut self, timeout: Duration) -> bool {
        if self.in_flight {
            match self.results.recv_timeout(timeout) {
                Ok(_) | Err(RecvTimeoutError::Disconnected) => self.in_flight = false,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        !self.in_flight
    }
}

impl Drop for AcquireWorker {
    fn drop(&mut self) {
        if !self.wait_idle(DRAIN_ON_DROP) {
            eprintln!(
                "sky-cua overlay: a frame acquire was still running at shutdown; its surfaces may outlive their windows"
            );
        }
        // Closing the job channel ends the thread. It is not joined: a stuck
        // acquire must not hold up the host's exit.
        self.jobs = None;
    }
}

#[cfg(target_os = "macos")]
fn with_autorelease_pool<T>(f: impl FnOnce() -> T) -> T {
    objc2::rc::autoreleasepool(|_| f())
}

#[cfg(not(target_os = "macos"))]
fn with_autorelease_pool<T>(f: impl FnOnce() -> T) -> T {
    f()
}
