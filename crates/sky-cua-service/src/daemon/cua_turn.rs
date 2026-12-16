//! Register before queuing so CancelTurn and the deadline cover the wait.
//! The registration outlives native cleanup, even on early returns.
use super::*;

pub(super) struct ActiveTurn<'a> {
    daemon: &'a ServiceDaemon,
    key: (String, String),
    pub(super) cancellation: CuaCancellation,
    pub(super) deadline: tokio::time::Instant,
}

impl Drop for ActiveTurn<'_> {
    fn drop(&mut self) {
        self.daemon
            .cua_cancellations
            .lock()
            .expect("CUA cancellation registry should not be poisoned")
            .remove(&self.key);
        // A dropped request may still own a worker in the middle of input.
        self.cancellation.cancel();
    }
}

impl ServiceDaemon {
    pub(super) async fn enter_turn(
        &self,
        context: &CuaRequestContext,
        cancellation: CuaCancellation,
    ) -> Result<(ActiveTurn<'_>, tokio::sync::MutexGuard<'_, ()>), Box<ServiceResponse>> {
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(u64::from(context.deadline_ms()));
        self.enter_turn_until(context, cancellation, deadline).await
    }

    pub(super) async fn enter_turn_until(
        &self,
        context: &CuaRequestContext,
        cancellation: CuaCancellation,
        deadline: tokio::time::Instant,
    ) -> Result<(ActiveTurn<'_>, tokio::sync::MutexGuard<'_, ()>), Box<ServiceResponse>> {
        let key = context.turn_key();
        let error = |code: &'static str, message: &str| {
            Box::new(cua_error_response(
                code,
                message,
                Some(context),
                Some("never"),
            ))
        };
        {
            let mut active = self
                .cua_cancellations
                .lock()
                .expect("CUA cancellation registry should not be poisoned");
            if active.contains_key(&key) {
                return Err(error(
                    "SKY_CUA_DUPLICATE_ACTIVE_TURN",
                    "an action with this session_id and turn_id is already active",
                ));
            }
            active.insert(key.clone(), cancellation.clone());
        }
        let turn = ActiveTurn {
            daemon: self,
            key,
            cancellation,
            deadline,
        };
        let lane = tokio::select! {
            biased;
            () = turn.cancellation.cancelled() => return Err(error(
                "SKY_CUA_TURN_CANCELLED", "turn cancelled waiting for desktop",
            )),
            () = tokio::time::sleep_until(deadline) => return Err(error(
                "SKY_CUA_DEADLINE_EXCEEDED", "the CUA deadline elapsed waiting for the desktop lane",
            )),
            lane = self.desktop_lane.lock() => lane,
        };
        sky_cua_platform::effect_trace::record(0, sky_cua_platform::effect_trace::Event::Queue);
        Ok((turn, lane))
    }
}
