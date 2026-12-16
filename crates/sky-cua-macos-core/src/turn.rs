//! Cancellation and effect tracking for one action.
//!
//! The AX lanes and CGEvent worker outlive individual async polls, so both
//! need the turn's cancellation signal. Once a write might have occurred,
//! cancellation can no longer mean "nothing happened".
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{ActionOutcome, CuaCancellation, MacEffectOutcome, MacEffectReceipt};

use crate::effects::Writer;

tokio::task_local! {
    static TURN: Turn;
}

/// One daemon request that may write to an application.
#[derive(Clone, Default)]
pub struct Turn {
    pub cancellation: CuaCancellation,
    started: Arc<AtomicBool>,
    writer: Writer,
    // JS turns pin both endpoints to a snapshot and supply their own
    // deadline. Desktop MCP keeps the ordinary drag and typing policies.
    pub js: bool,
    pub background_only: bool,
}

/// Whether an answer says that the action did what was asked. An unknown
/// effect is also returned as `Ok`.
pub trait Answer {
    fn succeeded(&self) -> bool;
}

impl Answer for ActionOutcome {
    fn succeeded(&self) -> bool {
        self.success
    }
}

impl Answer for MacEffectReceipt {
    fn succeeded(&self) -> bool {
        self.outcome == MacEffectOutcome::Verified
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Answer for () {
    fn succeeded(&self) -> bool {
        true
    }
}

impl Turn {
    pub fn desktop(cancellation: CuaCancellation, background_only: bool, writer: Writer) -> Self {
        Self {
            cancellation,
            background_only,
            writer,
            ..Default::default()
        }
    }

    pub async fn run<T: Answer>(
        cancellation: CuaCancellation,
        writer: Writer,
        work: impl Future<Output = Result<T, BackendError>>,
    ) -> Result<T, BackendError> {
        Self {
            cancellation,
            writer,
            js: true,
            ..Default::default()
        }
        .scope(work)
        .await
    }

    pub async fn scope<T: Answer>(
        self,
        work: impl Future<Output = Result<T, BackendError>>,
    ) -> Result<T, BackendError> {
        self.check()?;
        let result = self.clone().enter(work).await;
        self.check()?;
        if result.as_ref().is_ok_and(Answer::succeeded) {
            self.writer.finish();
        }
        result
    }

    /// Runs `work` as part of this turn from outside its task, such as from
    /// the blocking input worker.
    pub async fn enter<T>(self, work: impl Future<Output = T>) -> T {
        TURN.scope(self, work).await
    }

    pub fn current() -> Option<Self> {
        TURN.try_with(Clone::clone).ok()
    }

    pub fn cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }

    pub fn check(&self) -> Result<(), BackendError> {
        if self.cancelled() {
            if self.started.load(Ordering::SeqCst) {
                return Err(BackendError::new(
                    BackendErrorCode::CuaActionOutcomeUnknown,
                    "macOS input was interrupted after dispatch began; observe again",
                ));
            }
            return Err(BackendError {
                code: if self.js {
                    BackendErrorCode::InvalidRequest.as_str()
                } else {
                    "Cancelled"
                },
                message: "CUA turn cancelled before dispatch".into(),
            });
        }
        Ok(())
    }

    /// Call just before a write to an application.
    pub fn begin_write(&self) -> Result<(), BackendError> {
        self.check()?;
        self.writer.sending();
        self.started.store(true, Ordering::SeqCst);
        self.check()
    }

    /// Call after reading back what the last write changed.
    pub fn confirm_effect(&self) {
        self.writer.confirm();
    }

    /// Runs work that may still refuse before it posts its first event.
    pub fn post<T>(
        &self,
        work: impl FnOnce() -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        self.check()?;
        self.started.store(true, Ordering::SeqCst);
        self.check()?;
        self.writer.posting(work)
    }
}
