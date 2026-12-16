//! One replaceable surface. The producer never waits for a reader to finish.

use std::time::Duration;

use super::{FrameInfo, Status, ledger::Ledger};

pub(super) const MAX_AGE: Duration = Duration::from_millis(250);
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const VALIDATION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(super) struct Frame<T> {
    pub info: FrameInfo,
    pub surface: T,
}

pub(super) struct Latest<T> {
    frame: Option<Frame<T>>,
    watermark: Duration,
    deadline: Duration,
    validating: bool,
    awaiting_repaint: bool,
    pub status: Status,
    pub producer: u64,
    pub sequence: u64,
    pub dropped: u64,
    consumed: bool,
    pub invalidations: u64,
    pub ledger: Ledger<T>,
}

impl<T: Clone> Latest<T> {
    pub fn new(now: Duration) -> Self {
        Self {
            frame: None,
            watermark: now,
            deadline: now + IDLE_TIMEOUT,
            validating: false,
            awaiting_repaint: false,
            status: Status::Starting,
            producer: 0,
            sequence: 0,
            dropped: 0,
            consumed: false,
            invalidations: 0,
            ledger: Ledger::new(),
        }
    }

    pub fn begin_validation(&mut self, now: Duration) -> Result<(), Status> {
        self.check(now)?;
        self.validating = true;
        self.deadline = now + VALIDATION_TIMEOUT;
        Ok(())
    }

    pub fn idle(&mut self, now: Duration) {
        self.validating = false;
        self.deadline = now + IDLE_TIMEOUT;
    }

    pub fn check(&mut self, now: Duration) -> Result<(), Status> {
        if now >= self.deadline {
            self.invalidate(if self.validating {
                Status::Busy
            } else {
                Status::Expired
            });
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
            self.awaiting_repaint = false;
            let frame = self.frame.take();
            if status == Status::Stale {
                self.ledger.expire(frame);
            } else {
                self.ledger.interrupt();
            }
            self.invalidations += 1;
        }
    }

    /// Even a late callback captured during the uncertainty must be rejected.
    pub fn validated_again(&mut self, now: Duration) {
        self.fence(now);
        self.awaiting_repaint = !self.status.terminal();
    }

    pub fn fence(&mut self, now: Duration) {
        self.invalidate(Status::Incomplete);
        self.watermark = now;
    }

    /// Only a confirmed pause can request one refresh. An ordinary idle
    /// notification, expired frame or invalid sample cannot request one.
    pub fn take_refresh(&mut self) -> bool {
        if !self.validating || !std::mem::take(&mut self.awaiting_repaint) {
            return false;
        }
        // Retire this delegate atomically with the decision to replace it.
        self.producer += 1;
        true
    }

    pub fn receive(&mut self, producer: u64, sample: Result<Frame<T>, Status>, now: Duration) {
        if self.producer != producer {
            return;
        }
        match sample {
            Ok(frame) => self.push(frame, now),
            Err(status) => self.invalidate(status),
        }
    }

    pub fn has_frame(&self) -> bool {
        self.frame.is_some()
    }

    pub fn frame(&self) -> Option<&Frame<T>> {
        self.frame.as_ref()
    }

    pub fn push(&mut self, mut frame: Frame<T>, now: Duration) {
        if self.check(now).is_err() {
            return;
        }
        self.ledger.repainted();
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
        self.awaiting_repaint = false;
        self.sequence += 1;
        self.status = Status::Complete;
        frame.info.sequence = self.sequence;
        self.frame = Some(frame);
        self.ledger.held();
        self.consumed = false;
    }

    pub fn read(&mut self, now: Duration) -> Result<Frame<T>, Status> {
        self.check(now)?;
        self.idle(now);
        let mut frame = self.frame.clone().ok_or(self.status)?;
        frame.info.status = self.status;
        self.consumed = true;
        Ok(frame)
    }
}
