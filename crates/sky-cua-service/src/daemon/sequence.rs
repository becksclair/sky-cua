//! One FIFO writer admission, one consumable observation and at most four writes.
use super::*;
use sky_cua_platform::model::{
    ActionOutcome, MacEffectOutcome, MacSequence, MacSequenceDispatch, MacSequenceEvidence,
    MacSequenceReceipt, MacSequenceStop as Stop,
};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

/// Lets the operator session follow its own sequence and end it between steps.
/// No other caller passes one.
#[derive(Clone, Copy)]
pub(super) struct SequenceWatch<'a> {
    pub(super) progress: &'a tokio::sync::mpsc::Sender<MacSequenceEvidence>,
    /// The step in flight still proves its effect, so the result stays known.
    /// Cancelling the whole run instead makes a press in flight `Unknown`.
    pub(super) superseded: &'a CuaCancellation,
}

impl ServiceDaemon {
    pub(super) async fn sequence_current(
        &self,
        context: &CuaRequestContext,
        plan: &MacSequence,
        authority: &sky_cua_platform::model::AppShotEnvelope,
    ) -> bool {
        let snapshots = self.snapshots.lock().await;
        snapshots
            .get_if_latest(&plan.snapshot_id)
            .is_some_and(|current| {
                authority.coverage.semantics_complete
                    && !authority.coverage.projection_truncated
                    && context.appshot_id.as_deref() == Some(authority.appshot_id.as_str())
                    && mac_cua::matches_owner(authority, &context.session_id, &plan.window, current)
            })
    }

    pub(super) async fn run_sequence(
        &self,
        context: CuaRequestContext,
        plan: &MacSequence,
        cancel: CuaCancellation,
        watch: Option<SequenceWatch<'_>>,
    ) -> ServiceResponse {
        let progress = watch.map(|watch| watch.progress);
        if !self.backend.supports_mac_cua() {
            return mac_cua::unsupported(&context);
        }
        let invalid =
            |message| cua_error_response("SKY_CUA_INVALID_ARGUMENT", message, None, Some("never"));
        if let Err(message) = context.validate().and_then(|()| plan.validate()) {
            return invalid(message);
        }
        let Some(appshot) = context
            .appshot_id
            .as_deref()
            .filter(|id| (1..=128).contains(&id.len()))
        else {
            return invalid("a current window AppShot is required");
        };
        if context.session_id.len() > 128 || context.turn_id.len() > 128 {
            return invalid("identifier too long");
        }
        let mut receipt = MacSequenceReceipt {
            stop: Stop::Refused,
            verified: vec![],
            last_possible_write: None,
            skipped: plan.steps.iter().map(|step| step.id).collect(),
            revision: None,
        };
        let response = |receipt| ServiceResponse::MacSequence {
            session_id: context.session_id.clone(),
            turn_id: context.turn_id.clone(),
            snapshot_id: plan.snapshot_id.clone(),
            receipt,
        };
        // Same-host wall clock only at admission. Queueing, checks and every
        // native wait share a single monotonic deadline from here on.
        let now = Instant::now();
        let remaining = Duration::from_millis(plan.deadline_unix_ms).saturating_sub(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        );
        if remaining.is_zero() {
            receipt.stop = Stop::Deadline;
            return response(receipt);
        }
        if remaining > Duration::from_secs(5) {
            return invalid("sequence deadline must be within five seconds");
        }
        if plan.background_only {
            return response(receipt);
        }
        let deadline = now + remaining.min(Duration::from_millis(context.deadline_ms().into()));
        let (_turn, _lane) = match self
            .enter_turn_until(&context, cancel.clone(), deadline)
            .await
        {
            Ok(active) => active,
            Err(error) => {
                if Instant::now() >= deadline {
                    receipt.stop = Stop::Deadline;
                } else if cancel.is_cancelled() {
                    receipt.stop = Stop::Cancelled;
                } else {
                    return *error;
                }
                return response(receipt);
            }
        };
        if watch.is_none()
            && let Err(error) = self.check_reserved(Some(&plan.window.window_id))
        {
            return cua_error_response(error.code, error.message, Some(&context), Some("never"));
        }
        let (snapshot, authority) = {
            let mut snapshots = self.snapshots.lock().await;
            let Ok(source) = mac_cua::owned_snapshot(
                &snapshots,
                &context.session_id,
                Some(appshot),
                &plan.window,
                &plan.snapshot_id,
            ) else {
                tracing::info!(gate = "owner", "macOS sequence stopped");
                return response(receipt);
            };
            if !snapshots.is_latest(&plan.snapshot_id) || !plan.grounded(source) {
                tracing::info!(gate = "grounding", "macOS sequence stopped");
                return response(receipt);
            }
            let source = source.clone();
            (
                source,
                snapshots
                    .consume_appshot(appshot)
                    .expect("checked while locked"),
            )
        };
        let mut title_label = None;
        for (position, step) in plan.steps.iter().enumerate() {
            if !self.sequence_current(&context, plan, &authority).await {
                tracing::info!(gate = "current", "macOS sequence stopped");
                break;
            }
            // A verified step changes the window, never the owner, authority
            // or displays that the original observation was checked against.
            if let Err(error) = self.check_observation(&plan.snapshot_id).await {
                tracing::info!(
                    gate = "observation_lost",
                    code = error.code,
                    "macOS sequence stopped"
                );
                break;
            }
            let interruption = || {
                if Instant::now() >= deadline {
                    Some(Stop::Deadline)
                } else if cancel.is_cancelled() || progress.is_some_and(|tx| tx.is_closed()) {
                    Some(Stop::Cancelled)
                } else {
                    None
                }
            };
            if let Some(stop) = interruption() {
                receipt.stop = stop;
                break;
            }
            if watch.is_some_and(|watch| watch.superseded.is_cancelled()) {
                receipt.stop = Stop::Cancelled;
                break;
            }
            let started = Instant::now();
            let request = ActionRequest {
                action: ActionName::Click,
                appshot_id: None,
                snapshot_id: Some(snapshot.snapshot_id.clone()),
                element_index: Some(step.element_index),
                arguments: serde_json::json!({}),
                resolved_element: Some(snapshot.elements[step.element_index].clone()),
                resolved_target_element: None,
                resolved_capture: snapshot.capture.clone(),
                resolved_focused_app: snapshot.focused_app.clone(),
                environment: None,
            };
            let visual = self.overlay.begin(&request);
            let work = self.backend.execute_sequence_step(
                MacSequenceDispatch {
                    snapshot: &snapshot,
                    plan,
                    position,
                    title_label: &mut title_label,
                    deadline: deadline.into_std(),
                },
                cancel.clone(),
            );
            tokio::pin!(work);
            let interrupted = async {
                if let Some(tx) = progress {
                    tokio::select! {
                        () = tx.closed() => {},
                        () = tokio::time::sleep_until(deadline) => {},
                    }
                } else {
                    tokio::time::sleep_until(deadline).await;
                }
            };
            let result = tokio::select! {
                result = &mut work => result,
                () = interrupted => {
                    cancel.cancel();
                    // Never drop a possible write. Drain the native lane first.
                    work.await
                }
            };
            let possible = match &result {
                Ok(effect) => effect.possible_write || effect.outcome != MacEffectOutcome::Refused,
                Err(error) => error.code == BackendErrorCode::CuaActionOutcomeUnknown.as_str(),
            };
            if !possible {
                tracing::info!(gate = "no_write", "macOS sequence stopped");
                receipt.stop = interruption().unwrap_or(Stop::Refused);
                break;
            }
            receipt.last_possible_write = Some(step.id);
            receipt.skipped.remove(0);
            let Ok(effect) = result else {
                receipt.stop = Stop::Unknown;
                break;
            };
            let mut outcome = ActionOutcome {
                success: true,
                message: String::new(),
                code: "Completed".into(),
                diagnostics: vec![],
                agent_cursor: None,
            };
            if !effect.consistent_with(&outcome)
                || effect.revision <= receipt.revision.unwrap_or(0)
                || interruption().is_some()
            {
                receipt.stop = Stop::Unknown;
                break;
            }
            receipt.revision = Some(effect.revision);
            let evidence = MacSequenceEvidence {
                id: step.id,
                elapsed_us: started.elapsed().as_micros() as u64,
                effect,
            };
            receipt.verified.push(evidence.clone());
            visual.finish(&request, &mut outcome, Some(&cancel));
            if let Some(tx) = progress
                && tx.try_send(evidence).is_err()
            {
                receipt.stop = Stop::Cancelled;
                break;
            }
        }
        if receipt.verified.len() == plan.steps.len() {
            receipt.stop = Stop::Complete;
        } else if receipt.last_possible_write.is_some() {
            // An early stop skips the final step's drain (including a step-0
            // exit after dispatch before `verified` is populated). Wait for
            // every in-flight native press call before releasing the desktop
            // lane, and fail closed if any drained press returned an error.
            if self.backend.drain_sequence(plan.window.pid).await.is_err() {
                receipt.stop = Stop::Unknown;
            }
        }
        response(receipt)
    }
}
