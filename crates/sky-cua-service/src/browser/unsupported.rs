pub(crate) use sky_cua_platform::config::BrowserControlMode;
use sky_cua_platform::model::{
    BrowserRequest, BrowserRequestContext, BrowserResponse, BrowserStatusReport,
    BrowserTargetAvailability, BrowserTargetKind, DiagnosticEntry,
};

/// Type-compatible non-Unix placeholder. Production construction is prevented
/// by [`browser_control_mode`], which always reports browser control unsupported.
pub(crate) struct BrowserControlRuntime;
impl BrowserControlRuntime {
    pub(crate) fn new_with_mode(
        _mode: BrowserControlMode,
        _env: sky_cua_platform::Env,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self)
    }

    pub(crate) fn profile_changed(&self) -> bool {
        false
    }

    pub(crate) fn observe_mcp_client(
        &self,
        _provenance: &sky_cua_platform::model::BrowserCallerProvenance,
    ) {
    }

    pub(crate) async fn high_level(
        &self,
        _request: BrowserRequest,
        _context: BrowserRequestContext,
    ) -> Result<BrowserResponse, DiagnosticEntry> {
        Err(browser_control_unsupported_diagnostic())
    }

    pub(crate) async fn status_report(&self) -> BrowserStatusReport {
        unsupported_browser_status(vec![browser_control_unsupported_diagnostic()])
    }
}
pub(crate) fn browser_control_mode(
    _env: &sky_cua_platform::Env,
) -> Result<BrowserControlMode, DiagnosticEntry> {
    Err(browser_control_unsupported_diagnostic())
}

pub(crate) fn mark_bridge_activity() {}

pub(crate) fn browser_session_lingering() -> bool {
    false
}
pub(crate) fn browser_status_deadline_exceeded(reason: impl Into<String>) -> BrowserStatusReport {
    unsupported_browser_status(vec![DiagnosticEntry {
        code: "BrowserStatusTimedOut".to_owned(),
        message: reason.into(),
        details: None,
    }])
}

fn unsupported_browser_status(diagnostics: Vec<DiagnosticEntry>) -> BrowserStatusReport {
    BrowserStatusReport {
        enabled: false,
        available_targets: vec![BrowserTargetAvailability {
            target: BrowserTargetKind::UserChrome,
            available: false,
            detail: "Browse requires a Unix socket platform.".to_string(),
        }],
        tabs_known: None,
        browser_integration: None,
        control_plane: None,
        diagnostics,
    }
}

fn browser_control_unsupported_diagnostic() -> DiagnosticEntry {
    DiagnosticEntry {
        code: "BrowserControlUnsupported".to_string(),
        message: "Browse requires a Unix socket platform.".to_string(),
        details: None,
    }
}
