//! Frame acquisition on a thread of its own.
//!
//! On macOS, acquiring a frame (`CAMetalLayer nextDrawable`) blocks for about
//! a second when the window server has stopped compositing a panel before
//! AppKit reports it occluded, as when an opaque cover appears. The host runs
//! its socket and run loop on the main thread, so it acquires here instead
//! and waits only a bounded time for the result. A frame whose acquire is
//! still running ends drawing for that tick. The host steps motion only if
//! it has a frame to show, or if the overlay is hidden.
//!
//! While an acquire runs, the thread that draws must make no wgpu call on the
//! device: the acquire holds the device's fence, which configuring,
//! submitting and presenting all wait for. [`AcquireWorker::settle`] says
//! whether that is the case.
//!
//! The worker hands the surface back with each result, so the host's thread
//! releases the last reference to a surface it replaced during an acquire.

use std::{
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};

use super::wgpu::{AcquireTarget, AcquiredFrame, acquire_frame};

struct Job {
    device: ::wgpu::Device,
    target: AcquireTarget,
}

type JobResult = (Result<Option<AcquiredFrame>>, AcquireTarget);

#[derive(Debug)]
pub struct AcquireWorker {
    jobs: Sender<Job>,
    results: Receiver<JobResult>,
    in_flight: bool,
    /// An acquire error that arrived after its frame stopped waiting.
    late_failure: Option<anyhow::Error>,
}

/// Permission to start one drawing pass after polling the previous acquire.
pub(crate) struct DeviceIdle(());

impl DeviceIdle {
    pub(crate) fn poll(worker: Option<&mut AcquireWorker>) -> Option<Self> {
        (!worker.is_some_and(AcquireWorker::settle)).then_some(Self(()))
    }
}

/// What [`AcquireWorker::acquire`] produced within its wait.
pub enum Acquired {
    Done(Option<AcquiredFrame>),
    /// The acquire is still running. No more surfaces can draw this tick.
    Pending,
}

impl AcquireWorker {
    pub fn spawn() -> Result<Self> {
        let (jobs, job_rx) = mpsc::channel::<Job>();
        let (result_tx, results) = mpsc::channel::<JobResult>();
        thread::Builder::new()
            .name("sky-cua-overlay-acquire".to_string())
            .spawn(move || {
                while let Ok(Job { device, target }) = job_rx.recv() {
                    let frame = with_autorelease_pool(|| acquire_frame(&device, &target));
                    if let Err(mpsc::SendError(unsent)) = result_tx.send((frame, target)) {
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
            late_failure: None,
        })
    }

    /// Whether an earlier acquire is still running, so no wgpu call may be
    /// made on the device. A frame that arrived after its frame time gave up
    /// on it is discarded; only Metal returns a dropped frame to its layer,
    /// so only Metal platforms use the worker. An error is kept for
    /// [`Self::take_late_failure`].
    pub fn settle(&mut self) -> bool {
        if self.in_flight {
            match self.results.try_recv() {
                Ok((late, _target)) => {
                    self.in_flight = false;
                    if let Err(error) = late {
                        self.late_failure = Some(error);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.in_flight = false,
            }
        }
        self.in_flight
    }

    /// An acquire error that [`Self::settle`] collected after its frame had
    /// stopped waiting. It stays until the host fails the renderer closed
    /// and takes it with [`Self::take_late_failure`], so no caller that
    /// drops errors can lose it.
    pub fn late_failure(&self) -> Option<&anyhow::Error> {
        self.late_failure.as_ref()
    }

    pub fn take_late_failure(&mut self) -> Option<anyhow::Error> {
        self.late_failure.take()
    }

    /// Acquires the target's next frame on the worker, waiting at most `wait`.
    /// Call only after [`Self::settle`] returned `false`.
    pub fn acquire(
        &mut self,
        device: &::wgpu::Device,
        target: AcquireTarget,
        wait: Duration,
    ) -> Result<Acquired> {
        anyhow::ensure!(!self.in_flight, "an acquire is already running");
        self.jobs
            .send(Job {
                device: device.clone(),
                target,
            })
            .map_err(|_| anyhow!("the overlay frame-acquire thread has stopped"))?;
        self.in_flight = true;
        match self.results.recv_timeout(wait) {
            Ok((frame, _target)) => {
                self.in_flight = false;
                frame.map(Acquired::Done)
            }
            Err(RecvTimeoutError::Timeout) => Ok(Acquired::Pending),
            Err(RecvTimeoutError::Disconnected) => {
                self.in_flight = false;
                Err(anyhow!("the overlay frame-acquire thread has stopped"))
            }
        }
    }
}

#[cfg(test)]
impl AcquireWorker {
    /// A worker whose acquire runs until the returned value is dropped.
    pub(crate) fn with_running_acquire() -> (Self, impl Sized) {
        let (running, results) = mpsc::channel();
        let worker = Self {
            jobs: mpsc::channel().0,
            results,
            in_flight: true,
            late_failure: None,
        };
        (worker, running)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_acquire_blocks_device_access_without_waiting() {
        let (mut worker, running) = AcquireWorker::with_running_acquire();
        assert!(DeviceIdle::poll(None).is_some());
        assert!(DeviceIdle::poll(Some(&mut worker)).is_none());
        assert!(DeviceIdle::poll(Some(&mut worker)).is_none());
        drop(running);
        assert!(DeviceIdle::poll(Some(&mut worker)).is_some());
        assert!(!worker.in_flight);
    }
}
