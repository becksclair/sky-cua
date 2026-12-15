//! One replaceable surface. The producer never waits for a reader to finish.

use std::time::Duration;

use super::{FrameInfo, Status};

pub(super) const MAX_AGE: Duration = Duration::from_millis(250);
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(super) struct Frame<T> {
    pub info: FrameInfo,
    pub surface: T,
}

pub(super) struct Latest<T> {
    frame: Option<Frame<T>>,
    watermark: Duration,
    last_read: Duration,
    pub status: Status,
    pub sequence: u64,
    pub dropped: u64,
    consumed: bool,
    pub invalidations: u64,
}

impl<T: Clone> Latest<T> {
    pub fn new(now: Duration) -> Self {
        Self {
            frame: None,
            watermark: now,
            last_read: now,
            status: Status::Starting,
            sequence: 0,
            dropped: 0,
            consumed: false,
            invalidations: 0,
        }
    }

    pub fn check(&mut self, now: Duration) -> Result<(), Status> {
        if now.saturating_sub(self.last_read) >= IDLE_TIMEOUT {
            self.invalidate(Status::Expired);
        } else if self
            .frame
            .as_ref()
            .is_some_and(|f| now.saturating_sub(f.info.display_time) > MAX_AGE)
        {
            self.invalidate(Status::Stale);
        }
        if self.status.terminal() {
            Err(self.status)
        } else {
            Ok(())
        }
    }

    pub fn invalidate(&mut self, status: Status) {
        if self.status.terminal() {
            return;
        }
        self.status = status;
        if status != Status::Idle {
            self.frame = None;
            self.invalidations += 1;
        }
    }

    /// Even a late callback captured during the uncertainty must be rejected.
    pub fn validated_again(&mut self, now: Duration) {
        self.invalidate(Status::Incomplete);
        self.watermark = now;
    }

    pub fn push(&mut self, mut frame: Frame<T>, now: Duration) {
        if self.check(now).is_err() {
            return;
        }
        let presented = frame.info.display_time;
        if presented <= self.watermark || presented > now {
            self.dropped += 1;
            return;
        }
        self.watermark = presented;
        if now - presented > MAX_AGE {
            self.dropped += 1;
            self.invalidate(Status::Stale);
            return;
        }
        if self.frame.is_some() && !self.consumed {
            self.dropped += 1;
        }
        self.sequence += 1;
        self.status = Status::Complete;
        frame.info.sequence = self.sequence;
        self.frame = Some(frame);
        self.consumed = false;
    }

    pub fn read(&mut self, now: Duration) -> Result<Frame<T>, Status> {
        self.check(now)?;
        self.last_read = now;
        let mut frame = self.frame.clone().ok_or(self.status)?;
        frame.info.status = self.status;
        self.consumed = true;
        Ok(frame)
    }
}
