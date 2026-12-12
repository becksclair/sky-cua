use sky_cua_platform::model::{
    BrowserStatusReport, BrowserTargetAvailability, BrowserTargetKind, DiagnosticEntry,
};
pub(crate) fn browser_status_deadline_exceeded(reason: impl Into<String>) -> BrowserStatusReport {
    BrowserStatusReport {
        enabled: true,
        available_targets: vec![BrowserTargetAvailability {
            target: BrowserTargetKind::UserChrome,
            available: false,
            detail: "Browser status could not be completed within its deadline.".to_string(),
        }],
        tabs_known: None,
        browser_integration: None,
        control_plane: None,
        diagnostics: vec![DiagnosticEntry {
            code: "BrowserStatusTimedOut".to_string(),
            message: reason.into(),
            details: None,
        }],
    }
}
