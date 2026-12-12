//! Daemon-local browser scheduling and ownership core.

mod control;
mod group;
mod introspection;
mod lease;
mod operation;
mod persistence;
mod scheduler;

mod integration;

#[cfg(test)]
mod integration_tests;
#[cfg(test)]
mod tests;

pub(crate) use control::{
    AdmissionError, CancelResult, ControlPlane, QueueLimits, SubmitOperation,
};
pub(crate) use group::{GroupAdmission, GroupError, GroupSnapshot};
pub(crate) use integration::BrowserControlRuntime;
#[cfg(test)]
pub(crate) use lease::{IDLE_LEASE_MS, LeaseState};
pub(crate) use operation::{
    BrowserInstanceId, ClientId, Completion, CompletionCertainty, CompletionDisposition,
    DispatchOperation, Executor, ExecutorOutcome, GroupId, OperationClass, OperationId,
    OperationScope, Principal, TabKey, UpstreamCorrelation,
};
#[cfg(test)]
pub(crate) use operation::{
    SETTLEMENT_DEADLINE_MS, SettlementOutcome, SettlementResult, SettlementState,
};
#[cfg(test)]
pub(crate) use persistence::{RecoveryGroupHint, RecoveryJournal};
