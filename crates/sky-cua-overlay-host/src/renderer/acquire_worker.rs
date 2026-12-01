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
//!
//! The worker hands the surfaces back with each result, so the host's thread
//! releases the last reference to a surface it replaced during an acquire.

use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};

use super::wgpu::{AcquireTarget, Acquisition, acquire_frames};

struct Job {
    device: ::wgpu::Device,
    targets: Vec<AcquireTarget>,
}

type JobResult = (Acquisition, Vec<AcquireTarget>);

#[derive(Debug)]
pub struct AcquireWorker {
    jobs: Sender<Job>,
    results: Receiver<JobResult>,
    in_flight: bool,
}

/// What [`AcquireWorker::acquire`] produced within its wait.
pub enum Acquired {
    Done(Acquisition),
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
                    let acquisition = with_autorelease_pool(|| acquire_frames(&device, &targets));
                    if let Err(mpsc::SendError(unsent)) = result_tx.send((acquisition, targets)) {
                        // The host is gone and the process is exiting. Keep
                        // surface teardown off this thread.
                        std::mem::forget(unsent);
                        break;
                    }
                }
            })
            .context("failed to start the overlay frame-acquire thread")?;
        Ok(Self {
            jobs,
            results,
            in_flight: false,
        })
    }

    /// Whether an earlier acquire is still running, so no wgpu call may be
    /// made on the device. A result that arrived after its frame gave up on
    /// it is discarded: the frame it was for has passed. Only Metal returns a
    /// dropped frame to its layer, so only Metal platforms use the worker.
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
        self.jobs
            .send(Job {
                device: device.clone(),
                targets,
            })
            .map_err(|_| anyhow!("the overlay frame-acquire thread has stopped"))?;
        self.in_flight = true;
        match self.results.recv_timeout(wait) {
            Ok((acquisition, _targets)) => {
                self.in_flight = false;
                Ok(Acquired::Done(acquisition))
            }
            Err(RecvTimeoutError::Timeout) => Ok(Acquired::Pending),
            Err(RecvTimeoutError::Disconnected) => {
                self.in_flight = false;
                Err(anyhow!("the overlay frame-acquire thread has stopped"))
            }
        }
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
