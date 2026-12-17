//! Public pull-based IPC facade (`mac.operator_session.v1`) over the internal
//! interruptible operator session engine.
//!
//! Full-mode sessions immediately grant `Mutation`, `Preview`, and `Guidance`
//! authority to the authenticated local caller while preserving local takeover
//! (Escape closes, activity pauses), single-writer reservation, strict
//! revision/basis checking, verified-prefix reporting, and session-scoped
//! `caller_token` isolation.
//!
//! Read-only sessions observe the window without mutation authority, without
//! reserving the mutation slot, and without arming local takeover.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sky_cua_platform::model::{
    AppShotCaptureFlags, CuaCancellation, CuaRequestContext, MacSequenceEvidence, MacWindowTarget,
    OPERATOR_SESSION_DEFAULT_OPEN_WAIT_MS, OPERATOR_SESSION_DEFAULT_SETTLE_MS,
    OPERATOR_SESSION_DEFAULT_TTL_MS, OPERATOR_SESSION_MAX_SETTLE_MS,
    OPERATOR_SESSION_PROTOCOL_VERSION, OperatorBasis, OperatorCancelReason, OperatorCloseReason,
    OperatorCommand, OperatorControlMap, OperatorEvent, OperatorEventKind, OperatorPauseReason,
    OperatorProposeOutcome, OperatorProposeStatus, OperatorRefusal, OperatorRevisionCause,
    OperatorSessionAction, OperatorSessionMode, OperatorSessionPhase, OperatorSessionResult,
    ServiceResponse,
};
use tokio::io::AsyncWriteExt;
use tokio::time::Instant;

use super::contract::{Body, CloseReason, MAX_MESSAGE_BYTES, Message, PauseReason, Refusal};
use super::machine::{JOURNAL, Phase, Scope};
use super::{Consent, Control};
use crate::daemon::{ServiceDaemon, cua_error_response};
use crate::snapshot_manager::{Caller, DRAG_CALLER, caller};

const MAX_READ_ONLY_SESSIONS: usize = 8;
const SETTLE_POLL_SLICE: Duration = Duration::from_millis(25);
const INTERNAL_PIPE_CAPACITY: usize = 64 * 1024;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(3);

static PUBLIC_OWNER_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(in crate::daemon) struct PublicOperatorManager {
    full: tokio::sync::Mutex<Option<Arc<PublicFullSession>>>,
    read_only: tokio::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<PublicReadOnlySession>>>>,
}

struct PublicFullSession {
    session_id: String,
    caller_token: String,
    control: Control,
    consent: Consent,
    writer: tokio::sync::Mutex<Option<tokio::io::DuplexStream>>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    drained: tokio::sync::watch::Receiver<bool>,
}

struct OperatorTurnGuard<'a> {
    daemon: &'a ServiceDaemon,
    key: (String, String),
    cancellation: CuaCancellation,
    deadline: Instant,
}

impl Drop for OperatorTurnGuard<'_> {
    fn drop(&mut self) {
        self.daemon
            .cua_cancellations
            .lock()
            .expect("CUA cancellation registry should not be poisoned")
            .remove(&self.key);
        self.cancellation.cancel();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SendOutcome {
    Sent,
    Closed,
    Cancelled { wrote_any: bool },
    Deadline { wrote_any: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WaitStop {
    Settled,
    Timeout,
    Cancelled,
    Deadline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadOnlyAbort {
    Cancelled,
    Deadline,
}

struct PublicReadOnlySession {
    session_id: String,
    caller_token: String,
    window: MacWindowTarget,
    phase: OperatorSessionPhase,
    basis: OperatorBasis,
    snapshot_id: Option<String>,
    appshot_id: Option<String>,
    controls: Option<OperatorControlMap>,
    expires_at: Instant,
    journal: VecDeque<OperatorEvent>,
    seq: u64,
}

enum SessionLookup {
    Full(Arc<PublicFullSession>),
    ReadOnly(Arc<tokio::sync::Mutex<PublicReadOnlySession>>),
}

fn token_matches(expected: &str, provided: &str) -> bool {
    let a = expected.as_bytes();
    let b = provided.as_bytes();
    let len_eq = a.len() == b.len();
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    len_eq && diff == 0
}

fn generate_caller_token() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

fn next_internal_owner() -> Caller {
    if let Some(peer) = caller() {
        return peer;
    }
    let seq = PUBLIC_OWNER_COUNTER.fetch_add(1, Ordering::Relaxed);
    (std::process::id(), seq)
}

impl PublicFullSession {
    fn encode_message(&self, body: Body) -> Result<Vec<u8>, &'static str> {
        let message = Message {
            v: OPERATOR_SESSION_PROTOCOL_VERSION,
            session: self.session_id.clone(),
            body,
        };
        let mut line = serde_json::to_vec(&message).map_err(|_| "failed to serialize command")?;
        if line.len() + 1 > MAX_MESSAGE_BYTES {
            return Err("operator command exceeds maximum message size");
        }
        line.push(b'\n');
        Ok(line)
    }

    async fn send_encoded_line(
        &self,
        line: &[u8],
        cancellation: &CuaCancellation,
        deadline: Instant,
    ) -> SendOutcome {
        let mut guard = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                return SendOutcome::Cancelled { wrote_any: false };
            }
            () = tokio::time::sleep_until(deadline) => {
                return SendOutcome::Deadline { wrote_any: false };
            }
            guard = self.writer.lock() => guard,
        };
        let Some(writer) = guard.as_mut() else {
            return SendOutcome::Closed;
        };
        let mut written = 0usize;
        while written < line.len() {
            let n = tokio::select! {
                biased;
                () = cancellation.cancelled() => {
                    if written > 0 {
                        *guard = None;
                    }
                    return SendOutcome::Cancelled { wrote_any: written > 0 };
                }
                () = tokio::time::sleep_until(deadline) => {
                    if written > 0 {
                        *guard = None;
                    }
                    return SendOutcome::Deadline { wrote_any: written > 0 };
                }
                res = writer.write(&line[written..]) => match res {
                    Ok(0) | Err(_) => {
                        *guard = None;
                        return SendOutcome::Closed;
                    }
                    Ok(n) => n,
                },
            };
            written += n;
        }
        let flush_result = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                return SendOutcome::Cancelled { wrote_any: true };
            }
            () = tokio::time::sleep_until(deadline) => {
                return SendOutcome::Deadline { wrote_any: true };
            }
            res = writer.flush() => res,
        };
        if flush_result.is_err() {
            *guard = None;
            return SendOutcome::Closed;
        }
        SendOutcome::Sent
    }

    fn snapshot_result(
        &self,
        after_seq: u64,
        include_controls: bool,
        include_token: bool,
        propose: Option<OperatorProposeOutcome>,
    ) -> OperatorSessionResult {
        self.control.with(|m| {
            let phase = m.phase_wire();
            let basis = m.basis();
            let window = m.window().clone();
            let (snapshot_id, appshot_id, early_read_holds) = m.current_observation_meta();
            let controls = include_controls
                .then(|| m.current_controls().map(|map| (*map).clone()))
                .flatten();
            let (missed_events, events) = m.events_since(after_seq);
            let last_seq = m.seq();
            OperatorSessionResult {
                session_id: self.session_id.clone(),
                caller_token: include_token.then(|| self.caller_token.clone()),
                mode: OperatorSessionMode::Full,
                phase,
                basis,
                window,
                snapshot_id,
                appshot_id,
                early_read_holds,
                controls,
                events,
                last_seq,
                missed_events,
                propose,
            }
        })
    }

    async fn close_and_drain(&self) {
        self.control.stop();
        self.writer.lock().await.take();
        if let Some(handle) = self.task.lock().await.take() {
            let _ = tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, handle).await;
        } else {
            let mut drained = self.drained.clone();
            let _ =
                tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, drained.wait_for(|&done| done)).await;
        }
    }
}

impl PublicReadOnlySession {
    fn new(
        session_id: String,
        caller_token: String,
        window: MacWindowTarget,
        ttl: Duration,
    ) -> Self {
        let mut session = Self {
            session_id,
            caller_token,
            window: window.clone(),
            phase: OperatorSessionPhase::Observing,
            basis: OperatorBasis::default(),
            snapshot_id: None,
            appshot_id: None,
            controls: None,
            expires_at: Instant::now() + ttl,
            journal: VecDeque::with_capacity(JOURNAL),
            seq: 0,
        };
        session.emit(OperatorEventKind::Begin { window });
        session
    }

    fn is_expired(&self, now: Instant) -> bool {
        self.phase == OperatorSessionPhase::Closed || now >= self.expires_at
    }

    fn apply_observation(&mut self, observation: Option<super::machine::Observation>) {
        match observation {
            Some(obs) => {
                self.basis.observation += 1;
                self.phase = OperatorSessionPhase::Ready;
                let snapshot_id = obs.snapshot_id.clone();
                let appshot_id = obs.appshot_id.clone();
                self.snapshot_id = Some(snapshot_id.clone());
                self.appshot_id = Some(appshot_id.clone());
                self.controls = Some((*obs.controls).clone());
                self.emit(OperatorEventKind::Ready {
                    basis: self.basis,
                    appshot_id,
                    snapshot_id,
                    early_read_holds: true,
                });
            }
            None => {
                self.basis.control += 1;
                self.phase = OperatorSessionPhase::Paused;
                self.snapshot_id = None;
                self.appshot_id = None;
                self.controls = None;
                self.emit(OperatorEventKind::Paused {
                    reason: OperatorPauseReason::ObservationFailed,
                });
            }
        }
    }

    fn emit(&mut self, event: OperatorEventKind) {
        self.seq += 1;
        if self.journal.len() == JOURNAL {
            self.journal.pop_front();
        }
        self.journal.push_back(OperatorEvent {
            v: OPERATOR_SESSION_PROTOCOL_VERSION,
            session: self.session_id.clone(),
            seq: self.seq,
            event,
        });
    }

    fn events_since(&self, seen: u64) -> (u64, Vec<OperatorEvent>) {
        let oldest = self.journal.front().map_or(0, |event| event.seq);
        let events = self.journal.iter().filter(|event| event.seq > seen);
        (oldest.saturating_sub(seen + 1), events.cloned().collect())
    }

    fn snapshot_result(
        &self,
        after_seq: u64,
        include_controls: bool,
        include_token: bool,
        propose: Option<OperatorProposeOutcome>,
    ) -> OperatorSessionResult {
        let (missed_events, events) = self.events_since(after_seq);
        OperatorSessionResult {
            session_id: self.session_id.clone(),
            caller_token: include_token.then(|| self.caller_token.clone()),
            mode: OperatorSessionMode::ReadOnly,
            phase: self.phase,
            basis: self.basis,
            window: self.window.clone(),
            snapshot_id: self.snapshot_id.clone(),
            appshot_id: self.appshot_id.clone(),
            early_read_holds: self.snapshot_id.as_ref().map(|_| true),
            controls: include_controls.then(|| self.controls.clone()).flatten(),
            events,
            last_seq: self.seq,
            missed_events,
            propose,
        }
    }
}

impl ServiceDaemon {
    /// Cleanly stops any active public operator session and awaits native drain
    /// on daemon shutdown so local takeover event taps are disarmed.
    pub(crate) async fn shutdown_operator(&self) {
        let full = self.public_operator.full.lock().await.take();
        if let Some(session) = full {
            session.close_and_drain().await;
        }
        self.public_operator.read_only.lock().await.clear();
    }

    pub(in crate::daemon) async fn handle_mac_operator_session(
        self: &Arc<Self>,
        context: CuaRequestContext,
        action: OperatorSessionAction,
        cancellation: CuaCancellation,
    ) -> ServiceResponse {
        if !self.backend.supports_mac_cua() {
            return cua_error_response(
                "SKY_CUA_TARGET_UNAVAILABLE",
                "macOS operator sessions are unavailable on this service",
                Some(&context),
                Some("never"),
            );
        }
        if let Err(message) = context.validate() {
            return cua_error_response(
                "SKY_CUA_INVALID_CONTEXT",
                message,
                Some(&context),
                Some("never"),
            );
        }
        if context.appshot_id.is_some() {
            return cua_error_response(
                "SKY_CUA_INVALID_ARGUMENT",
                "mac_operator_session does not accept context.appshot_id",
                Some(&context),
                Some("never"),
            );
        }
        if let Err(message) = action.validate() {
            return cua_error_response(
                "SKY_CUA_INVALID_ARGUMENT",
                message,
                Some(&context),
                Some("never"),
            );
        }

        let turn = match self.register_operator_turn(&context, cancellation) {
            Ok(turn) => turn,
            Err(response) => return *response,
        };
        let cancellation = turn.cancellation.clone();
        let turn_deadline = turn.deadline;

        match action {
            OperatorSessionAction::Open {
                target,
                frontmost,
                mode,
                ttl_ms,
                wait_ms,
                include_controls,
            } => {
                self.operator_open(
                    context,
                    target,
                    frontmost,
                    mode,
                    ttl_ms,
                    wait_ms,
                    include_controls,
                    cancellation,
                    turn_deadline,
                )
                .await
            }
            OperatorSessionAction::Poll {
                session_id,
                caller_token,
                after_seq,
                wait_ms,
                include_controls,
            } => {
                self.operator_poll(
                    context,
                    &session_id,
                    &caller_token,
                    after_seq,
                    wait_ms,
                    include_controls,
                    cancellation,
                    turn_deadline,
                )
                .await
            }
            OperatorSessionAction::Propose {
                session_id,
                caller_token,
                command,
                wait_ms,
                include_controls,
            } => {
                self.operator_propose(
                    context,
                    &session_id,
                    &caller_token,
                    *command,
                    wait_ms,
                    include_controls,
                    cancellation,
                    turn_deadline,
                )
                .await
            }
            OperatorSessionAction::Revise {
                session_id,
                caller_token,
            } => {
                self.operator_revise(context, &session_id, &caller_token)
                    .await
            }
            OperatorSessionAction::Cancel {
                session_id,
                caller_token,
                command_id,
            } => {
                self.operator_cancel(context, &session_id, &caller_token, command_id)
                    .await
            }
            OperatorSessionAction::Pause {
                session_id,
                caller_token,
            } => {
                self.operator_pause(context, &session_id, &caller_token)
                    .await
            }
            OperatorSessionAction::Resume {
                session_id,
                caller_token,
                settle_ms,
                wait_ms,
                include_controls,
            } => {
                self.operator_resume(
                    context,
                    &session_id,
                    &caller_token,
                    settle_ms,
                    wait_ms,
                    include_controls,
                    cancellation,
                    turn_deadline,
                )
                .await
            }
            OperatorSessionAction::Close {
                session_id,
                caller_token,
            } => {
                self.operator_close(context, &session_id, &caller_token)
                    .await
            }
        }
    }

    fn register_operator_turn(
        &self,
        context: &CuaRequestContext,
        cancellation: CuaCancellation,
    ) -> Result<OperatorTurnGuard<'_>, Box<ServiceResponse>> {
        let key = context.turn_key();
        {
            let mut active = self
                .cua_cancellations
                .lock()
                .expect("CUA cancellation registry should not be poisoned");
            if active.contains_key(&key) {
                return Err(Box::new(cua_error_response(
                    "SKY_CUA_DUPLICATE_ACTIVE_TURN",
                    "an action with this session_id and turn_id is already active",
                    Some(context),
                    Some("never"),
                )));
            }
            active.insert(key.clone(), cancellation.clone());
        }
        let deadline = Instant::now() + Duration::from_millis(u64::from(context.deadline_ms()));
        Ok(OperatorTurnGuard {
            daemon: self,
            key,
            cancellation,
            deadline,
        })
    }

    async fn resolve_operator_target(
        &self,
        context: &CuaRequestContext,
        target: Option<MacWindowTarget>,
        frontmost: bool,
        cancellation: &CuaCancellation,
        turn_deadline: Instant,
    ) -> Result<MacWindowTarget, Box<ServiceResponse>> {
        if let Some(window) = target {
            return Ok(window);
        }
        debug_assert!(frontmost);
        let effective_deadline = turn_deadline.min(Instant::now() + self.desktop_request_deadline);
        let focused = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                return Err(Box::new(cua_error_response(
                    "SKY_CUA_TURN_CANCELLED",
                    "operator session open cancelled while resolving focused window",
                    Some(context),
                    Some("never"),
                )));
            }
            () = tokio::time::sleep_until(effective_deadline) => {
                return Err(Box::new(cua_error_response(
                    "SKY_CUA_DEADLINE_EXCEEDED",
                    "timed out resolving focused macOS window",
                    Some(context),
                    Some("never"),
                )));
            }
            focused = self.backend.focused_window() => focused,
        };
        let window = match focused {
            Ok(Some(window)) => window,
            Ok(None) => {
                return Err(Box::new(cua_error_response(
                    "SKY_CUA_TARGET_UNAVAILABLE",
                    "no focused macOS window is available for the operator session",
                    Some(context),
                    Some("never"),
                )));
            }
            Err(error) => {
                return Err(Box::new(cua_error_response(
                    error.code,
                    error.message,
                    Some(context),
                    Some("never"),
                )));
            }
        };
        let Some(pid) = window.pid.filter(|pid| (1..=i32::MAX as u32).contains(pid)) else {
            return Err(Box::new(cua_error_response(
                "SKY_CUA_TARGET_UNAVAILABLE",
                "focused window has no valid PID",
                Some(context),
                Some("never"),
            )));
        };
        if !window
            .window_id
            .parse::<u32>()
            .is_ok_and(|id| id > 0 && id.to_string() == window.window_id)
        {
            return Err(Box::new(cua_error_response(
                "SKY_CUA_TARGET_UNAVAILABLE",
                "focused window has no valid macOS window_id",
                Some(context),
                Some("never"),
            )));
        }
        Ok(MacWindowTarget {
            window_id: window.window_id,
            pid,
        })
    }

    async fn lookup_session(
        &self,
        context: &CuaRequestContext,
        session_id: &str,
        caller_token: &str,
    ) -> Result<SessionLookup, Box<ServiceResponse>> {
        if let Some(full) = self.public_operator.full.lock().await.clone()
            && full.session_id == session_id
        {
            if !token_matches(&full.caller_token, caller_token) {
                return Err(Box::new(cua_error_response(
                    "SKY_CUA_OPERATOR_FOREIGN",
                    "caller_token does not own this operator session",
                    Some(context),
                    Some("never"),
                )));
            }
            return Ok(SessionLookup::Full(full));
        }

        let ro = {
            let mut map = self.public_operator.read_only.lock().await;
            let found = map.get(session_id).cloned();
            if let Some(entry) = found {
                let expired = {
                    let guard = entry.lock().await;
                    guard.is_expired(Instant::now()) && guard.phase != OperatorSessionPhase::Closed
                };
                if expired {
                    map.remove(session_id);
                    None
                } else {
                    Some(entry)
                }
            } else {
                None
            }
        };
        if let Some(entry) = ro {
            let guard = entry.lock().await;
            if !token_matches(&guard.caller_token, caller_token) {
                return Err(Box::new(cua_error_response(
                    "SKY_CUA_OPERATOR_FOREIGN",
                    "caller_token does not own this operator session",
                    Some(context),
                    Some("never"),
                )));
            }
            drop(guard);
            return Ok(SessionLookup::ReadOnly(entry));
        }

        Err(Box::new(cua_error_response(
            "SKY_CUA_OPERATOR_NOT_FOUND",
            "unknown or closed operator session_id",
            Some(context),
            Some("never"),
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn operator_open(
        self: &Arc<Self>,
        context: CuaRequestContext,
        target: Option<MacWindowTarget>,
        frontmost: bool,
        mode: OperatorSessionMode,
        ttl_ms: Option<u32>,
        wait_ms: Option<u32>,
        include_controls: bool,
        cancellation: CuaCancellation,
        turn_deadline: Instant,
    ) -> ServiceResponse {
        let window = match self
            .resolve_operator_target(&context, target, frontmost, &cancellation, turn_deadline)
            .await
        {
            Ok(window) => window,
            Err(response) => return *response,
        };
        let ttl =
            Duration::from_millis(u64::from(ttl_ms.unwrap_or(OPERATOR_SESSION_DEFAULT_TTL_MS)));

        match mode {
            OperatorSessionMode::ReadOnly => {
                self.operator_open_read_only(
                    context,
                    window,
                    ttl,
                    include_controls,
                    cancellation,
                    turn_deadline,
                )
                .await
            }
            OperatorSessionMode::Full => {
                self.operator_open_full(
                    context,
                    window,
                    ttl,
                    wait_ms.unwrap_or(OPERATOR_SESSION_DEFAULT_OPEN_WAIT_MS),
                    include_controls,
                    cancellation,
                    turn_deadline,
                )
                .await
            }
        }
    }

    async fn evict_expired_read_only(
        map: &mut HashMap<String, Arc<tokio::sync::Mutex<PublicReadOnlySession>>>,
        now: Instant,
    ) {
        let mut expired_ids = Vec::new();
        for (id, entry) in map.iter() {
            if entry.lock().await.is_expired(now) {
                expired_ids.push(id.clone());
            }
        }
        for id in expired_ids {
            map.remove(&id);
        }
    }

    async fn operator_open_read_only(
        &self,
        context: CuaRequestContext,
        window: MacWindowTarget,
        ttl: Duration,
        include_controls: bool,
        cancellation: CuaCancellation,
        turn_deadline: Instant,
    ) -> ServiceResponse {
        {
            let mut map = self.public_operator.read_only.lock().await;
            Self::evict_expired_read_only(&mut map, Instant::now()).await;
            if map.len() >= MAX_READ_ONLY_SESSIONS {
                return cua_error_response(
                    "SKY_CUA_OPERATOR_BUSY",
                    "too many concurrent read_only operator sessions; close one first",
                    Some(&context),
                    Some("never"),
                );
            }
        }

        let session_id = uuid::Uuid::new_v4().to_string();
        let caller_token = generate_caller_token();
        let observation = match self
            .read_only_observe(
                &session_id,
                1,
                0,
                &window,
                cancellation.clone(),
                turn_deadline,
            )
            .await
        {
            Ok(observation) => observation,
            Err(ReadOnlyAbort::Cancelled) => {
                return cua_error_response(
                    "SKY_CUA_TURN_CANCELLED",
                    "operator session open cancelled",
                    Some(&context),
                    Some("never"),
                );
            }
            Err(ReadOnlyAbort::Deadline) => {
                return cua_error_response(
                    "SKY_CUA_DEADLINE_EXCEEDED",
                    "operator session open deadline exceeded",
                    Some(&context),
                    Some("never"),
                );
            }
        };

        let mut session = PublicReadOnlySession::new(session_id.clone(), caller_token, window, ttl);
        session.apply_observation(observation);
        let result = session.snapshot_result(0, include_controls, true, None);
        {
            let mut map = self.public_operator.read_only.lock().await;
            Self::evict_expired_read_only(&mut map, Instant::now()).await;
            if map.len() >= MAX_READ_ONLY_SESSIONS {
                return cua_error_response(
                    "SKY_CUA_OPERATOR_BUSY",
                    "too many concurrent read_only operator sessions; close one first",
                    Some(&context),
                    Some("never"),
                );
            }
            map.insert(session_id, Arc::new(tokio::sync::Mutex::new(session)));
        }

        ServiceResponse::MacOperatorSession {
            session_id: context.session_id,
            turn_id: context.turn_id,
            result: Box::new(result),
        }
    }

    async fn read_only_observe(
        &self,
        session_id: &str,
        number: u64,
        control_gen: u64,
        window: &MacWindowTarget,
        cancellation: CuaCancellation,
        turn_deadline: Instant,
    ) -> Result<Option<super::machine::Observation>, ReadOnlyAbort> {
        let remaining_ms = turn_deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .clamp(1, u128::from(u32::MAX)) as u32;
        let context = CuaRequestContext {
            session_id: session_id.to_owned(),
            turn_id: format!("ro-read-{number}-{control_gen}"),
            appshot_id: None,
            deadline_ms: Some(remaining_ms),
        };
        let read_cancel = CuaCancellation::new();
        let capture = self.capture_mac_appshot(
            context,
            format!("operator-ro-{number}-{control_gen}"),
            Some(window.clone()),
            false,
            AppShotCaptureFlags {
                include_ax_text: true,
            },
            read_cancel.clone(),
        );
        let response = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                read_cancel.cancel();
                return Err(ReadOnlyAbort::Cancelled);
            }
            () = tokio::time::sleep_until(turn_deadline) => {
                read_cancel.cancel();
                return Err(ReadOnlyAbort::Deadline);
            }
            response = capture => response,
        };
        if cancellation.is_cancelled() {
            return Err(ReadOnlyAbort::Cancelled);
        }
        let ServiceResponse::AppShotCapture { result } = response else {
            if let ServiceResponse::Error { ref code, .. } = response {
                if code == "SKY_CUA_TURN_CANCELLED" {
                    return Err(ReadOnlyAbort::Cancelled);
                }
                if code == "SKY_CUA_DEADLINE_EXCEEDED" {
                    return Err(ReadOnlyAbort::Deadline);
                }
            }
            return Ok(None);
        };
        let Some(shot) = result.appshot else {
            return Ok(None);
        };
        Ok(self.operator_observation(&shot).await)
    }

    #[allow(clippy::too_many_arguments)]
    async fn operator_open_full(
        self: &Arc<Self>,
        context: CuaRequestContext,
        window: MacWindowTarget,
        ttl: Duration,
        wait_ms: u32,
        include_controls: bool,
        cancellation: CuaCancellation,
        turn_deadline: Instant,
    ) -> ServiceResponse {
        // Evict any previously closed public session before reserving the slot.
        let stale = {
            let mut slot = self.public_operator.full.lock().await;
            if let Some(existing) = slot.as_ref() {
                if !existing.control.holds_slot() {
                    slot.take()
                } else {
                    return cua_error_response(
                        "SKY_CUA_OPERATOR_BUSY",
                        "an operator session is already active; close it before opening another",
                        Some(&context),
                        Some("never"),
                    );
                }
            } else {
                None
            }
        };
        if let Some(existing) = stale {
            existing.close_and_drain().await;
        }

        let internal_owner = next_internal_owner();
        let (operator, consent) = match self.begin_operator_with_owner(window, internal_owner) {
            Ok(pair) => pair,
            Err(Refusal::Busy) => {
                return cua_error_response(
                    "SKY_CUA_OPERATOR_BUSY",
                    "an operator session is already active; close it before opening another",
                    Some(&context),
                    Some("never"),
                );
            }
            Err(Refusal::Unsupported) => {
                return cua_error_response(
                    "SKY_CUA_TARGET_UNAVAILABLE",
                    "macOS operator sessions are unavailable on this service",
                    Some(&context),
                    Some("never"),
                );
            }
            Err(_) => {
                return cua_error_response(
                    "SKY_CUA_INTERNAL",
                    "unable to begin operator session",
                    Some(&context),
                    Some("never"),
                );
            }
        };

        let control = operator.control();
        let session_id = control.session_id();
        let caller_token = generate_caller_token();

        // Direct full permissions for authenticated local callers: grant
        // Preview, Guidance, and Mutation immediately with no extra approval hoop.
        consent.authorize(Scope::Preview, ttl);
        consent.authorize(Scope::Guidance, ttl);
        consent.authorize(Scope::Mutation, ttl);

        let (pipe_writer, pipe_reader) = tokio::io::duplex(INTERNAL_PIPE_CAPACITY);
        let (drained_tx, drained_rx) = tokio::sync::watch::channel(false);
        let daemon = Arc::clone(self);
        let expires_at = Instant::now() + ttl;
        let ttl_control = control.clone();
        let task = tokio::spawn(async move {
            let ttl_watchdog = tokio::spawn(async move {
                let mut latest = ttl_control.subscribe_latest();
                loop {
                    if ttl_control.over() {
                        return;
                    }
                    tokio::select! {
                        () = tokio::time::sleep_until(expires_at) => {
                            ttl_control.with(|m| m.close(CloseReason::Idle));
                            return;
                        }
                        changed = latest.changed() => {
                            if changed.is_err() || ttl_control.over() {
                                return;
                            }
                        }
                    }
                }
            });
            DRAG_CALLER
                .scope(
                    Some(internal_owner),
                    daemon.serve_operator(operator, pipe_reader),
                )
                .await;
            ttl_watchdog.abort();
            let _ = drained_tx.send(true);
        });

        let session = Arc::new(PublicFullSession {
            session_id,
            caller_token,
            control,
            consent,
            writer: tokio::sync::Mutex::new(Some(pipe_writer)),
            task: tokio::sync::Mutex::new(Some(task)),
            drained: drained_rx,
        });

        *self.public_operator.full.lock().await = Some(Arc::clone(&session));

        if wait_ms > 0 {
            let wait_deadline = Instant::now() + Duration::from_millis(u64::from(wait_ms));
            match wait_until_ready_or_settled(
                &session.control,
                wait_deadline,
                turn_deadline,
                &cancellation,
            )
            .await
            {
                WaitStop::Settled | WaitStop::Timeout => {}
                abort @ (WaitStop::Cancelled | WaitStop::Deadline) => {
                    session.close_and_drain().await;
                    let mut slot = self.public_operator.full.lock().await;
                    if slot
                        .as_ref()
                        .is_some_and(|current| Arc::ptr_eq(current, &session))
                    {
                        *slot = None;
                    }
                    let (code, message) = match abort {
                        WaitStop::Cancelled => {
                            ("SKY_CUA_TURN_CANCELLED", "operator session open cancelled")
                        }
                        WaitStop::Deadline => (
                            "SKY_CUA_DEADLINE_EXCEEDED",
                            "operator session open deadline exceeded",
                        ),
                        _ => unreachable!(),
                    };
                    return cua_error_response(code, message, Some(&context), Some("never"));
                }
            }
        }

        let result = session.snapshot_result(0, include_controls, true, None);
        ServiceResponse::MacOperatorSession {
            session_id: context.session_id,
            turn_id: context.turn_id,
            result: Box::new(result),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn operator_poll(
        &self,
        context: CuaRequestContext,
        session_id: &str,
        caller_token: &str,
        after_seq: u64,
        wait_ms: u32,
        include_controls: bool,
        cancellation: CuaCancellation,
        turn_deadline: Instant,
    ) -> ServiceResponse {
        let session = match self
            .lookup_session(&context, session_id, caller_token)
            .await
        {
            Ok(session) => session,
            Err(response) => return *response,
        };
        match session {
            SessionLookup::Full(session) => {
                session.control.touch();
                if wait_ms > 0 && !session.control.closed() && session.control.seq() <= after_seq {
                    let poll_deadline = Instant::now() + Duration::from_millis(u64::from(wait_ms));
                    let mut latest = session.control.subscribe_latest();
                    while !session.control.closed() && session.control.seq() <= after_seq {
                        tokio::select! {
                            biased;
                            () = cancellation.cancelled() => {
                                return cua_error_response(
                                    "SKY_CUA_TURN_CANCELLED",
                                    "operator session poll cancelled",
                                    Some(&context),
                                    Some("never"),
                                );
                            }
                            () = tokio::time::sleep_until(turn_deadline), if turn_deadline < poll_deadline => {
                                return cua_error_response(
                                    "SKY_CUA_DEADLINE_EXCEEDED",
                                    "operator session poll deadline exceeded",
                                    Some(&context),
                                    Some("never"),
                                );
                            }
                            () = tokio::time::sleep_until(poll_deadline) => break,
                            changed = latest.changed() => {
                                if changed.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
                let result = session.snapshot_result(after_seq, include_controls, false, None);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
            SessionLookup::ReadOnly(entry) => {
                let guard = entry.lock().await;
                let result = guard.snapshot_result(after_seq, include_controls, false, None);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn operator_propose(
        &self,
        context: CuaRequestContext,
        session_id: &str,
        caller_token: &str,
        command: OperatorCommand,
        wait_ms: u32,
        include_controls: bool,
        cancellation: CuaCancellation,
        turn_deadline: Instant,
    ) -> ServiceResponse {
        let session = match self
            .lookup_session(&context, session_id, caller_token)
            .await
        {
            Ok(session) => session,
            Err(response) => return *response,
        };
        let command_id = command.id;
        let step_ids: Vec<u16> = command.plan.steps().iter().map(|s| s.id).collect();
        match session {
            SessionLookup::ReadOnly(entry) => {
                let mut guard = entry.lock().await;
                let start_seq = guard.seq;
                guard.emit(OperatorEventKind::Refused {
                    command: command_id,
                    reason: OperatorRefusal::NoGrant,
                });
                let propose = OperatorProposeOutcome {
                    command_id,
                    status: OperatorProposeStatus::Refused,
                    refusal: Some(OperatorRefusal::NoGrant),
                    cancel_reason: None,
                    verified: Vec::new(),
                    skipped: step_ids,
                    possible_write: None,
                };
                let result =
                    guard.snapshot_result(start_seq, include_controls, false, Some(propose));
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
            SessionLookup::Full(session) => {
                let encoded = match session.encode_message(Body::Propose {
                    command: Box::new(command),
                }) {
                    Ok(line) => line,
                    Err(message) => {
                        return cua_error_response(
                            "SKY_CUA_INVALID_ARGUMENT",
                            message,
                            Some(&context),
                            Some("never"),
                        );
                    }
                };
                let start_seq = session.control.seq();
                let refused_not_ready = |session: &PublicFullSession| {
                    let propose = OperatorProposeOutcome {
                        command_id,
                        status: OperatorProposeStatus::Refused,
                        refusal: Some(OperatorRefusal::NotReady),
                        cancel_reason: None,
                        verified: Vec::new(),
                        skipped: step_ids.clone(),
                        possible_write: None,
                    };
                    let result =
                        session.snapshot_result(start_seq, include_controls, false, Some(propose));
                    ServiceResponse::MacOperatorSession {
                        session_id: context.session_id.clone(),
                        turn_id: context.turn_id.clone(),
                        result: Box::new(result),
                    }
                };
                if session.control.over() {
                    return refused_not_ready(&session);
                }
                match session
                    .send_encoded_line(&encoded, &cancellation, turn_deadline)
                    .await
                {
                    SendOutcome::Sent => {}
                    SendOutcome::Closed => return refused_not_ready(&session),
                    SendOutcome::Cancelled { wrote_any } => {
                        if wrote_any {
                            session
                                .control
                                .with(|m| m.cancel_queued_or_running(command_id, Instant::now()));
                        }
                        return cua_error_response(
                            "SKY_CUA_TURN_CANCELLED",
                            "operator session propose cancelled",
                            Some(&context),
                            Some("never"),
                        );
                    }
                    SendOutcome::Deadline { wrote_any } => {
                        if wrote_any {
                            session
                                .control
                                .with(|m| m.cancel_queued_or_running(command_id, Instant::now()));
                        }
                        return cua_error_response(
                            "SKY_CUA_DEADLINE_EXCEEDED",
                            "operator session propose deadline exceeded",
                            Some(&context),
                            Some("never"),
                        );
                    }
                }

                // Wait for the operator loop to either refuse or admit `command_id`.
                let mut latest = session.control.subscribe_latest();
                let admit_limit = Instant::now() + Duration::from_secs(2);
                let admit_deadline = admit_limit.min(turn_deadline);
                loop {
                    let (_, events) = session.control.with(|m| m.events_since(start_seq));
                    let seen_refusal = events.iter().find_map(|ev| match ev.event {
                        OperatorEventKind::Refused { command, reason } if command == command_id => {
                            Some(reason)
                        }
                        _ => None,
                    });
                    if let Some(reason) = seen_refusal {
                        let propose = OperatorProposeOutcome {
                            command_id,
                            status: OperatorProposeStatus::Refused,
                            refusal: Some(reason),
                            cancel_reason: None,
                            verified: Vec::new(),
                            skipped: step_ids,
                            possible_write: None,
                        };
                        let result = session.snapshot_result(
                            start_seq,
                            include_controls,
                            false,
                            Some(propose),
                        );
                        return ServiceResponse::MacOperatorSession {
                            session_id: context.session_id,
                            turn_id: context.turn_id,
                            result: Box::new(result),
                        };
                    }
                    let has_event = events
                        .iter()
                        .any(|ev| event_belongs_to_command(&ev.event, command_id));
                    if has_event {
                        break;
                    }
                    let (is_running, is_over) = session
                        .control
                        .with(|m| (m.running_command() == Some(command_id), m.over()));
                    if is_running {
                        break;
                    }
                    if is_over {
                        return refused_not_ready(&session);
                    }
                    tokio::select! {
                        biased;
                        () = cancellation.cancelled() => {
                            session
                                .control
                                .with(|m| m.cancel_queued_or_running(command_id, Instant::now()));
                            return cua_error_response(
                                "SKY_CUA_TURN_CANCELLED",
                                "operator session propose cancelled",
                                Some(&context),
                                Some("never"),
                            );
                        }
                        () = tokio::time::sleep_until(admit_deadline) => {
                            if turn_deadline <= admit_limit {
                                session
                                    .control
                                    .with(|m| m.cancel_queued_or_running(command_id, Instant::now()));
                                return cua_error_response(
                                    "SKY_CUA_DEADLINE_EXCEEDED",
                                    "operator session propose deadline exceeded",
                                    Some(&context),
                                    Some("never"),
                                );
                            }
                            break;
                        }
                        changed = latest.changed() => {
                            if changed.is_err() {
                                break;
                            }
                        }
                    }
                }

                // Wait for command execution if requested.
                if wait_ms > 0 {
                    let wait_deadline = Instant::now() + Duration::from_millis(u64::from(wait_ms));
                    loop {
                        let (_, events) = session.control.with(|m| m.events_since(start_seq));
                        let outcome = summarize_propose(command_id, &step_ids, &events);
                        if outcome.status != OperatorProposeStatus::Admitted
                            || session.control.closed()
                        {
                            if include_controls
                                && outcome.status == OperatorProposeStatus::Verified
                                && Instant::now() < wait_deadline.min(turn_deadline)
                            {
                                let _ = wait_until_ready_or_settled(
                                    &session.control,
                                    wait_deadline,
                                    turn_deadline,
                                    &cancellation,
                                )
                                .await;
                            }
                            break;
                        }
                        tokio::select! {
                            biased;
                            () = cancellation.cancelled() => {
                                session
                                    .control
                                    .with(|m| m.cancel_queued_or_running(command_id, Instant::now()));
                                return cua_error_response(
                                    "SKY_CUA_TURN_CANCELLED",
                                    "operator session propose cancelled",
                                    Some(&context),
                                    Some("never"),
                                );
                            }
                            () = tokio::time::sleep_until(turn_deadline), if turn_deadline < wait_deadline => {
                                session
                                    .control
                                    .with(|m| m.cancel_queued_or_running(command_id, Instant::now()));
                                return cua_error_response(
                                    "SKY_CUA_DEADLINE_EXCEEDED",
                                    "operator session propose deadline exceeded",
                                    Some(&context),
                                    Some("never"),
                                );
                            }
                            () = tokio::time::sleep_until(wait_deadline) => break,
                            changed = latest.changed() => {
                                if changed.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }

                let (_, events) = session.control.with(|m| m.events_since(start_seq));
                let has_event = events
                    .iter()
                    .any(|ev| event_belongs_to_command(&ev.event, command_id));
                if !has_event && session.control.over() {
                    return refused_not_ready(&session);
                }
                let propose = summarize_propose(command_id, &step_ids, &events);
                let result =
                    session.snapshot_result(start_seq, include_controls, false, Some(propose));
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
        }
    }

    async fn operator_revise(
        &self,
        context: CuaRequestContext,
        session_id: &str,
        caller_token: &str,
    ) -> ServiceResponse {
        let session = match self
            .lookup_session(&context, session_id, caller_token)
            .await
        {
            Ok(session) => session,
            Err(response) => return *response,
        };
        match session {
            SessionLookup::Full(session) => {
                let start_seq = session.control.seq();
                session.control.with(|m| m.revise_intent(Instant::now()));
                let result = session.snapshot_result(start_seq, false, false, None);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
            SessionLookup::ReadOnly(entry) => {
                let mut guard = entry.lock().await;
                let start_seq = guard.seq;
                if guard.phase != OperatorSessionPhase::Closed {
                    guard.basis.intent += 1;
                    let basis = guard.basis;
                    guard.emit(OperatorEventKind::Revision {
                        basis,
                        cause: OperatorRevisionCause::Intent,
                    });
                }
                let result = guard.snapshot_result(start_seq, false, false, None);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
        }
    }

    async fn operator_cancel(
        &self,
        context: CuaRequestContext,
        session_id: &str,
        caller_token: &str,
        command_id: u64,
    ) -> ServiceResponse {
        let session = match self
            .lookup_session(&context, session_id, caller_token)
            .await
        {
            Ok(session) => session,
            Err(response) => return *response,
        };
        match session {
            SessionLookup::Full(session) => {
                let start_seq = session.control.seq();
                session
                    .control
                    .with(|m| m.cancel_command(command_id, Instant::now()));
                let result = session.snapshot_result(start_seq, false, false, None);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
            SessionLookup::ReadOnly(entry) => {
                let guard = entry.lock().await;
                let result = guard.snapshot_result(guard.seq, false, false, None);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
        }
    }

    async fn operator_pause(
        &self,
        context: CuaRequestContext,
        session_id: &str,
        caller_token: &str,
    ) -> ServiceResponse {
        let session = match self
            .lookup_session(&context, session_id, caller_token)
            .await
        {
            Ok(session) => session,
            Err(response) => return *response,
        };
        match session {
            SessionLookup::Full(session) => {
                let start_seq = session.control.seq();
                session.control.pause(PauseReason::Requested);
                let result = session.snapshot_result(start_seq, false, false, None);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
            SessionLookup::ReadOnly(entry) => {
                let mut guard = entry.lock().await;
                let start_seq = guard.seq;
                if guard.phase != OperatorSessionPhase::Closed
                    && guard.phase != OperatorSessionPhase::Paused
                {
                    guard.basis.control += 1;
                    guard.phase = OperatorSessionPhase::Paused;
                    guard.snapshot_id = None;
                    guard.appshot_id = None;
                    guard.controls = None;
                    guard.emit(OperatorEventKind::Paused {
                        reason: OperatorPauseReason::Requested,
                    });
                }
                let result = guard.snapshot_result(start_seq, false, false, None);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn operator_resume(
        &self,
        context: CuaRequestContext,
        session_id: &str,
        caller_token: &str,
        settle_ms: Option<u32>,
        wait_ms: Option<u32>,
        include_controls: bool,
        cancellation: CuaCancellation,
        turn_deadline: Instant,
    ) -> ServiceResponse {
        let session = match self
            .lookup_session(&context, session_id, caller_token)
            .await
        {
            Ok(session) => session,
            Err(response) => return *response,
        };
        match session {
            SessionLookup::Full(session) => {
                let (phase, running) = session
                    .control
                    .with(|m| (m.phase(), m.running_command().is_some()));
                if phase != Phase::Paused {
                    return cua_error_response(
                        "SKY_CUA_OPERATOR_NOT_READY",
                        "operator session is not paused",
                        Some(&context),
                        Some("never"),
                    );
                }
                if running {
                    return cua_error_response(
                        "SKY_CUA_OPERATOR_BUSY",
                        "operator session still has work draining",
                        Some(&context),
                        Some("never"),
                    );
                }

                let settle = settle_ms.unwrap_or(OPERATOR_SESSION_DEFAULT_SETTLE_MS);
                if let Err(response) = wait_for_quiet_input(
                    &session.control,
                    settle,
                    &context,
                    &cancellation,
                    turn_deadline,
                )
                .await
                {
                    return *response;
                }

                let start_seq = session.control.seq();
                if let Err(reason) = session.consent.resume() {
                    let (code, message) = match reason {
                        Refusal::Busy => (
                            "SKY_CUA_OPERATOR_BUSY",
                            "operator session still has work draining",
                        ),
                        Refusal::NoGrant => (
                            "SKY_CUA_OPERATOR_NOT_READY",
                            "operator session mutation grant has expired",
                        ),
                        _ => (
                            "SKY_CUA_OPERATOR_NOT_READY",
                            "operator session cannot resume from its current state",
                        ),
                    };
                    return cua_error_response(code, message, Some(&context), Some("never"));
                }

                let wait = wait_ms.unwrap_or(OPERATOR_SESSION_DEFAULT_OPEN_WAIT_MS);
                if wait > 0 {
                    let wait_deadline = Instant::now() + Duration::from_millis(u64::from(wait));
                    match wait_until_ready_or_settled(
                        &session.control,
                        wait_deadline,
                        turn_deadline,
                        &cancellation,
                    )
                    .await
                    {
                        WaitStop::Settled | WaitStop::Timeout => {}
                        WaitStop::Cancelled => {
                            return cua_error_response(
                                "SKY_CUA_TURN_CANCELLED",
                                "operator session resume cancelled",
                                Some(&context),
                                Some("never"),
                            );
                        }
                        WaitStop::Deadline => {
                            return cua_error_response(
                                "SKY_CUA_DEADLINE_EXCEEDED",
                                "operator session resume deadline exceeded",
                                Some(&context),
                                Some("never"),
                            );
                        }
                    }
                }

                let result = session.snapshot_result(start_seq, include_controls, false, None);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
            SessionLookup::ReadOnly(entry) => {
                let (window, read_num, start_seq, observing_control) = {
                    let mut guard = entry.lock().await;
                    if guard.phase != OperatorSessionPhase::Paused {
                        return cua_error_response(
                            "SKY_CUA_OPERATOR_NOT_READY",
                            "operator session is not paused",
                            Some(&context),
                            Some("never"),
                        );
                    }
                    let start_seq = guard.seq;
                    guard.basis.control += 1;
                    let observing_control = guard.basis.control;
                    guard.phase = OperatorSessionPhase::Observing;
                    let basis = guard.basis;
                    guard.emit(OperatorEventKind::Revision {
                        basis,
                        cause: OperatorRevisionCause::Resumed,
                    });
                    (
                        guard.window.clone(),
                        guard.basis.observation + 1,
                        start_seq,
                        observing_control,
                    )
                };
                match self
                    .read_only_observe(
                        session_id,
                        read_num,
                        observing_control,
                        &window,
                        cancellation.clone(),
                        turn_deadline,
                    )
                    .await
                {
                    Err(abort) => {
                        let mut guard = entry.lock().await;
                        if guard.phase == OperatorSessionPhase::Observing
                            && guard.basis.control == observing_control
                        {
                            guard.basis.control += 1;
                            guard.phase = OperatorSessionPhase::Paused;
                            guard.emit(OperatorEventKind::Paused {
                                reason: OperatorPauseReason::ObservationFailed,
                            });
                        }
                        let (code, message) = match abort {
                            ReadOnlyAbort::Cancelled => (
                                "SKY_CUA_TURN_CANCELLED",
                                "operator session resume cancelled",
                            ),
                            ReadOnlyAbort::Deadline => (
                                "SKY_CUA_DEADLINE_EXCEEDED",
                                "operator session resume deadline exceeded",
                            ),
                        };
                        cua_error_response(code, message, Some(&context), Some("never"))
                    }
                    Ok(observation) => {
                        let mut guard = entry.lock().await;
                        if guard.phase == OperatorSessionPhase::Observing
                            && guard.basis.control == observing_control
                        {
                            guard.apply_observation(observation);
                        }
                        let result =
                            guard.snapshot_result(start_seq, include_controls, false, None);
                        ServiceResponse::MacOperatorSession {
                            session_id: context.session_id,
                            turn_id: context.turn_id,
                            result: Box::new(result),
                        }
                    }
                }
            }
        }
    }

    async fn operator_close(
        &self,
        context: CuaRequestContext,
        session_id: &str,
        caller_token: &str,
    ) -> ServiceResponse {
        let session = match self
            .lookup_session(&context, session_id, caller_token)
            .await
        {
            Ok(session) => session,
            Err(response) => return *response,
        };
        match session {
            SessionLookup::Full(session) => {
                let start_seq = session.control.seq();
                session.close_and_drain().await;
                let result = session.snapshot_result(start_seq, false, false, None);
                let mut slot = self.public_operator.full.lock().await;
                if slot
                    .as_ref()
                    .is_some_and(|current| Arc::ptr_eq(current, &session))
                {
                    *slot = None;
                }
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
            SessionLookup::ReadOnly(entry) => {
                let result = {
                    let mut guard = entry.lock().await;
                    let start_seq = guard.seq;
                    if guard.phase != OperatorSessionPhase::Closed {
                        guard.basis.control += 1;
                        guard.phase = OperatorSessionPhase::Closed;
                        guard.snapshot_id = None;
                        guard.appshot_id = None;
                        guard.controls = None;
                        guard.emit(OperatorEventKind::Closed {
                            reason: OperatorCloseReason::Requested,
                        });
                    }
                    guard.snapshot_result(start_seq, false, false, None)
                };
                self.public_operator
                    .read_only
                    .lock()
                    .await
                    .remove(session_id);
                ServiceResponse::MacOperatorSession {
                    session_id: context.session_id,
                    turn_id: context.turn_id,
                    result: Box::new(result),
                }
            }
        }
    }
}

/// Waits until `control` reaches `Ready`, `Paused`, `Stopped`, or `Closed`, or
/// until `wait_deadline` / `turn_deadline` / `cancellation`.
async fn wait_until_ready_or_settled(
    control: &Control,
    wait_deadline: Instant,
    turn_deadline: Instant,
    cancellation: &CuaCancellation,
) -> WaitStop {
    let mut latest = control.subscribe_latest();
    loop {
        let phase = control.with(|m| m.phase());
        if matches!(
            phase,
            Phase::Ready | Phase::Paused | Phase::Stopped | Phase::Closed
        ) {
            return WaitStop::Settled;
        }
        tokio::select! {
            biased;
            () = cancellation.cancelled() => return WaitStop::Cancelled,
            () = tokio::time::sleep_until(turn_deadline), if turn_deadline < wait_deadline => {
                return WaitStop::Deadline;
            }
            () = tokio::time::sleep_until(wait_deadline) => return WaitStop::Timeout,
            changed = latest.changed() => {
                if changed.is_err() {
                    return WaitStop::Settled;
                }
            }
        }
    }
}

/// Waits for `settle_ms` of quiet local input (no held keys/buttons and no new
/// interruption ticks), strictly bounded by `OPERATOR_SESSION_MAX_SETTLE_MS`
/// and `turn_deadline`.
async fn wait_for_quiet_input(
    control: &Control,
    settle_ms: u32,
    context: &CuaRequestContext,
    cancellation: &CuaCancellation,
    turn_deadline: Instant,
) -> Result<(), Box<ServiceResponse>> {
    if settle_ms == 0 {
        if let Some((_, false)) = control.local_mark_and_idle() {
            return Err(Box::new(cua_error_response(
                "SKY_CUA_OPERATOR_INPUT_BUSY",
                "local keyboard or mouse input is still held; release input before resuming",
                Some(context),
                Some("never"),
            )));
        }
        return Ok(());
    }

    let start = Instant::now();
    let quiet_needed = Duration::from_millis(u64::from(settle_ms));
    let settle_limit = start + Duration::from_millis(u64::from(OPERATOR_SESSION_MAX_SETTLE_MS));
    let hard_deadline = settle_limit.min(turn_deadline);
    let (mut last_mark, mut quiet_since) = match control.local_mark_and_idle() {
        Some((mark, true)) => (Some(mark), Some(start)),
        Some((mark, false)) => (Some(mark), None),
        None => (None, Some(start)),
    };

    loop {
        if control.over() {
            return Ok(());
        }
        let now = Instant::now();
        match control.local_mark_and_idle() {
            Some((mark, idle)) => {
                if !idle || last_mark.is_some_and(|prev| prev != mark) {
                    last_mark = Some(mark);
                    quiet_since = None;
                } else {
                    last_mark = Some(mark);
                    let since = *quiet_since.get_or_insert(now);
                    if now.duration_since(since) >= quiet_needed {
                        return Ok(());
                    }
                }
            }
            None => {
                let since = *quiet_since.get_or_insert(now);
                if now.duration_since(since) >= quiet_needed {
                    return Ok(());
                }
            }
        }
        if now >= hard_deadline {
            if turn_deadline < settle_limit && now >= turn_deadline {
                return Err(Box::new(cua_error_response(
                    "SKY_CUA_DEADLINE_EXCEEDED",
                    "operator session resume deadline exceeded while waiting for local input to settle",
                    Some(context),
                    Some("never"),
                )));
            }
            return Err(Box::new(cua_error_response(
                "SKY_CUA_OPERATOR_INPUT_BUSY",
                "local input did not settle before the resume settle window expired",
                Some(context),
                Some("never"),
            )));
        }
        let step_deadline = (now + SETTLE_POLL_SLICE).min(hard_deadline);
        tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                return Err(Box::new(cua_error_response(
                    "SKY_CUA_TURN_CANCELLED",
                    "operator session resume cancelled while waiting for local input to settle",
                    Some(context),
                    Some("never"),
                )));
            }
            () = tokio::time::sleep_until(step_deadline) => {}
        }
    }
}

fn event_belongs_to_command(event: &OperatorEventKind, command_id: u64) -> bool {
    matches!(
        event,
        OperatorEventKind::Refused { command, .. }
            | OperatorEventKind::Verified { command, .. }
            | OperatorEventKind::Superseded { command, .. }
            | OperatorEventKind::Cancelled { command, .. }
            | OperatorEventKind::Unknown { command, .. }
            if *command == command_id
    )
}

fn summarize_propose(
    command_id: u64,
    all_step_ids: &[u16],
    events: &[OperatorEvent],
) -> OperatorProposeOutcome {
    let mut verified: Vec<MacSequenceEvidence> = Vec::new();
    let mut status = OperatorProposeStatus::Admitted;
    let mut refusal: Option<OperatorRefusal> = None;
    let mut cancel_reason: Option<OperatorCancelReason> = None;
    let mut skipped: Vec<u16> = Vec::new();
    let mut possible_write: Option<u16> = None;

    for ev in events {
        match &ev.event {
            OperatorEventKind::Refused { command, reason } if *command == command_id => {
                status = OperatorProposeStatus::Refused;
                refusal = Some(*reason);
                skipped = all_step_ids.to_vec();
            }
            OperatorEventKind::Verified {
                command,
                step,
                remaining,
                ..
            } if *command == command_id => {
                verified.push(step.clone());
                if *remaining == 0 && status == OperatorProposeStatus::Admitted {
                    status = OperatorProposeStatus::Verified;
                }
            }
            OperatorEventKind::Superseded {
                command,
                skipped: s,
                ..
            } if *command == command_id => {
                status = OperatorProposeStatus::Superseded;
                skipped = s.clone();
            }
            OperatorEventKind::Cancelled {
                command,
                reason,
                skipped: s,
                ..
            } if *command == command_id => {
                status = OperatorProposeStatus::Cancelled;
                cancel_reason = Some(*reason);
                skipped = s.clone();
            }
            OperatorEventKind::Unknown {
                command,
                possible_write: pw,
                skipped: s,
                ..
            } if *command == command_id => {
                status = OperatorProposeStatus::Unknown;
                possible_write = *pw;
                skipped = s.clone();
            }
            _ => {}
        }
    }

    if status == OperatorProposeStatus::Admitted {
        let done_count = verified.len().min(all_step_ids.len());
        skipped = all_step_ids[done_count..].to_vec();
    }

    OperatorProposeOutcome {
        command_id,
        status,
        refusal,
        cancel_reason,
        verified,
        skipped,
        possible_write,
    }
}
