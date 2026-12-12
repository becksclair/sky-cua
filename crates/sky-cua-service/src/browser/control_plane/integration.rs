use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sky_cua_platform::model::{
    BROWSER_CONTROL_PROTOCOL_VERSION, BrowserCallerKind, BrowserCallerProvenance,
    BrowserClientSurface, BrowserControlClientSummary, BrowserControlEventKind,
    BrowserControlPlaneSnapshot, BrowserMcpClientInfo, BrowserMigrationMode, BrowserRequest,
    BrowserRequestContext, BrowserResponse, BrowserSessionIdentity, BrowserStatusReport,
    BrowserTargetAvailability, BrowserTargetKind, DiagnosticEntry,
};
use tokio::sync::Mutex;

use super::introspection;
use super::{
    AdmissionError, BrowserInstanceId, CancelResult, ClientId, Completion, CompletionCertainty,
    CompletionDisposition, ControlPlane, Executor, ExecutorOutcome, GroupAdmission, GroupError,
    GroupId, GroupSnapshot, OperationClass, OperationId, OperationScope, Principal, QueueLimits,
    SubmitOperation, TabKey, UpstreamCorrelation,
};
use crate::codex_browser_compat::{
    CodexBackendReply, CodexBrowserBackend, CodexCallerLifecycle, CodexConnectionContext,
    CodexNormalizedRequest, CodexOperationClass, CodexOperationScope,
};

mod browse;
mod codex;
mod executor;
mod runtime;
mod state;
mod support;

pub(crate) use state::BrowserControlRuntime;
pub(super) use state::{IntegrationExecutor, IntegrationPayload, OperationReservation, Shared};
pub(in crate::browser::control_plane) use support::*;

const RUNTIME_ERROR_CODE: i64 = -32072;
const CLIENT_RESULT_LIMIT: usize = 64;
const CLIENT_LABEL_LIMIT: usize = 128;
const LEASE_TICK_INTERVAL: Duration = Duration::from_secs(1);

use std::sync::atomic::{AtomicU64, Ordering};
static DAEMON_GENERATION_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A lexically sortable, fixed-width daemon generation. Nanoseconds establish
/// startup order and the process-local suffix prevents clock-resolution
/// collisions during rapid replacement or deterministic tests.
pub(crate) fn fixed_width_daemon_generation() -> String {
    let epoch_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u128::from(u64::MAX)) as u64;
    let sequence = DAEMON_GENERATION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{epoch_ns:020}{:010}{sequence:020}", std::process::id())
}
