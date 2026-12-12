use super::*;

pub(in crate::browser::control_plane) fn authoritative_tab_owners(
    groups: Vec<super::GroupSnapshot>,
) -> HashMap<TabKey, GroupId> {
    let mut authoritative = HashMap::new();
    for group in groups {
        if matches!(group.admission, super::GroupAdmission::Released) {
            continue;
        }
        for tab in group.members {
            authoritative.insert(tab, group.group_id.clone());
        }
    }
    authoritative
}

#[cfg(not(test))]
pub(in crate::browser::control_plane) fn default_recovery_path() -> Option<std::io::Result<PathBuf>>
{
    Some(
        sky_cua_platform::paths::sky_cua_state_dir()
            .map(|path| path.join(super::super::persistence::RECOVERY_JOURNAL_FILE)),
    )
}

#[cfg(test)]
pub(in crate::browser::control_plane) fn default_recovery_path() -> Option<std::io::Result<PathBuf>>
{
    None
}

pub(in crate::browser::control_plane) async fn remember_operation_reservation(
    shared: &Shared,
    operation_id: OperationId,
    tab: TabKey,
    group_id: GroupId,
    principal: Principal,
) {
    shared.operation_reservations.lock().await.insert(
        operation_id,
        OperationReservation {
            tab,
            group_id,
            principal,
        },
    );
}

pub(in crate::browser::control_plane) async fn commit_operation_reservation(
    shared: &Shared,
    operation_id: &OperationId,
) {
    shared
        .operation_reservations
        .lock()
        .await
        .remove(operation_id);
}

pub(in crate::browser::control_plane) async fn release_operation_reservation(
    shared: &Shared,
    operation_id: &OperationId,
) {
    let reservation = shared
        .operation_reservations
        .lock()
        .await
        .remove(operation_id);
    if let Some(reservation) = reservation {
        shared
            .tab_owners
            .lock()
            .await
            .retain(|tab, owner| tab != &reservation.tab || owner != &reservation.group_id);
    }
}

pub(in crate::browser::control_plane) async fn release_operation_reservation_if_definitive(
    shared: &Shared,
    operation_id: &OperationId,
    certainty: &CompletionCertainty,
) {
    if certainty != &CompletionCertainty::Ambiguous {
        release_operation_reservation(shared, operation_id).await;
    }
}

pub(in crate::browser::control_plane) fn bounded_label(value: &str) -> String {
    value.chars().take(CLIENT_LABEL_LIMIT).collect()
}

pub(in crate::browser::control_plane) fn principal_from_mcp(
    context: &BrowserRequestContext,
) -> Principal {
    let session_id = if context.logical_identity.session_id.is_empty() {
        &context.provenance.connection_id
    } else {
        context.logical_identity.session_id.as_str()
    };
    Principal::new(
        format!(
            "mcp:{}:session:{}",
            caller_name(context.provenance.caller),
            session_id,
        ),
        unsafe { libc::geteuid() },
    )
}

pub(in crate::browser::control_plane) fn caller_name(caller: BrowserCallerKind) -> &'static str {
    match caller {
        BrowserCallerKind::CodexDesktop => "codex_desktop",
        BrowserCallerKind::CodexCli => "codex_cli",
        BrowserCallerKind::OpenClaw => "openclaw",
        BrowserCallerKind::OpenCode => "opencode",
        BrowserCallerKind::Pi => "pi",
        BrowserCallerKind::DirectMcp => "direct_mcp",
        BrowserCallerKind::LegacyUnknown => "legacy_unknown",
    }
}
pub(in crate::browser::control_plane) fn logical_group_key(
    session_id: &str,
    thread_id: Option<&str>,
) -> String {
    match thread_id.filter(|thread| !thread.is_empty()) {
        Some(thread) => format!("session:{session_id}:thread:{thread}"),
        None => format!("session:{session_id}"),
    }
}
pub(in crate::browser::control_plane) fn high_level_tab_id(
    request: &BrowserRequest,
) -> Option<&str> {
    match request {
        BrowserRequest::ClaimTab { tab_id, .. }
        | BrowserRequest::MoveMouse { tab_id, .. }
        | BrowserRequest::Navigate { tab_id, .. }
        | BrowserRequest::ObserveAppShot { tab_id, .. }
        | BrowserRequest::Snapshot { tab_id, .. }
        | BrowserRequest::Screenshot { tab_id, .. }
        | BrowserRequest::Click { tab_id, .. }
        | BrowserRequest::ClickElement { tab_id, .. }
        | BrowserRequest::TypeText { tab_id, .. }
        | BrowserRequest::TypeTextElement { tab_id, .. }
        | BrowserRequest::PressKey { tab_id, .. }
        | BrowserRequest::Scroll { tab_id, .. }
        | BrowserRequest::Eval { tab_id, .. } => Some(tab_id),
        _ => None,
    }
}
pub(in crate::browser::control_plane) fn high_level_class(
    request: &BrowserRequest,
) -> OperationClass {
    match request {
        BrowserRequest::Status
        | BrowserRequest::ListTabs { .. }
        | BrowserRequest::ObserveAppShot { .. }
        | BrowserRequest::Snapshot { .. }
        | BrowserRequest::Screenshot { .. } => OperationClass::ReadOnly,
        BrowserRequest::MoveMouse { .. } => OperationClass::AbsoluteSet,
        BrowserRequest::Open { .. } | BrowserRequest::ClaimTab { .. } => {
            OperationClass::BrowserGlobal
        }
        _ => OperationClass::Mutation,
    }
}
pub(in crate::browser::control_plane) fn codex_class(class: CodexOperationClass) -> OperationClass {
    match class {
        CodexOperationClass::ReadOnly => OperationClass::ReadOnly,
        CodexOperationClass::AbsoluteSet => OperationClass::AbsoluteSet,
        CodexOperationClass::Mutation => OperationClass::Mutation,
    }
}

pub(in crate::browser::control_plane) fn append_response_diagnostic(
    response: &mut BrowserResponse,
    diagnostic: DiagnosticEntry,
) {
    match response {
        BrowserResponse::ListTabs { response } => response.diagnostics.push(diagnostic),
        BrowserResponse::Open { response } => response.diagnostics.push(diagnostic),
        BrowserResponse::ClaimTab { response } => response.diagnostics.push(diagnostic),
        BrowserResponse::MoveMouse { response } => response.diagnostics.push(diagnostic),
        BrowserResponse::Navigate { response } => response.diagnostics.push(diagnostic),
        BrowserResponse::Snapshot { response } => response.diagnostics.push(diagnostic),
        BrowserResponse::Screenshot { response } => response.diagnostics.push(diagnostic),
        BrowserResponse::Click { response }
        | BrowserResponse::TypeText { response }
        | BrowserResponse::PressKey { response }
        | BrowserResponse::Scroll { response } => response.diagnostics.push(diagnostic),
        BrowserResponse::Eval { response } => response.diagnostics.push(diagnostic),
        BrowserResponse::AppShot { response } => response.appshot.diagnostics.push(diagnostic),
        BrowserResponse::AppShotRequired { .. } => {}
        BrowserResponse::Status { report } => report.diagnostics.push(diagnostic),
    }
}
pub(in crate::browser::control_plane) fn completion_response<T: serde::de::DeserializeOwned>(
    completion: Completion,
) -> Result<T, DiagnosticEntry> {
    if completion.disposition != CompletionDisposition::Success {
        return Err(runtime_diagnostic(
            "BrowserControlOperationFailed",
            &completion.detail,
        ));
    }
    serde_json::from_str(&completion.detail)
        .map_err(|error| runtime_diagnostic("BrowserControlMalformedResult", &error.to_string()))
}
pub(in crate::browser::control_plane) fn admission_diagnostic(
    error: AdmissionError,
) -> DiagnosticEntry {
    runtime_diagnostic("BrowserControlAdmissionRejected", &format!("{error:?}"))
}
pub(in crate::browser::control_plane) fn group_diagnostic(
    error: super::GroupError,
) -> DiagnosticEntry {
    runtime_diagnostic("BrowserOwnershipRejected", &format!("{error:?}"))
}
pub(in crate::browser::control_plane) fn runtime_diagnostic(
    code: &str,
    message: &str,
) -> DiagnosticEntry {
    DiagnosticEntry {
        code: code.to_owned(),
        message: message.to_owned(),
        details: None,
    }
}
pub(in crate::browser::control_plane) fn backend_error(message: String) -> CodexBackendReply {
    CodexBackendReply::Error(json!({"code":RUNTIME_ERROR_CODE,"message":message}))
}
pub(in crate::browser::control_plane) fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}
