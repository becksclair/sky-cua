use super::*;
impl ServiceDaemon {
    pub(super) async fn handle_browser_request(
        &self,
        request: BrowserRequest,
        context: Option<sky_cua_platform::model::BrowserRequestContext>,
    ) -> ServiceResponse {
        if let BrowserRequest::Snapshot {
            text_limit,
            element_limit,
            ..
        }
        | BrowserRequest::ObserveAppShot {
            text_limit,
            element_limit,
            ..
        } = &request
        {
            if text_limit.is_some_and(|value| value > BROWSER_SNAPSHOT_MAX_TEXT_LIMIT) {
                return error_response(
                    "InvalidRequest",
                    format!(
                        "browser_snapshot text_limit must be at most {BROWSER_SNAPSHOT_MAX_TEXT_LIMIT}"
                    ),
                );
            }
            if element_limit.is_some_and(|value| value > BROWSER_SNAPSHOT_MAX_ELEMENT_LIMIT) {
                return error_response(
                    "InvalidRequest",
                    format!(
                        "browser_snapshot element_limit must be at most {BROWSER_SNAPSHOT_MAX_ELEMENT_LIMIT}"
                    ),
                );
            }
        }
        if let BrowserRequest::ObserveAppShot {
            capture_timeout_ms: Some(value),
            ..
        } = &request
            && !sky_cua_platform::model::is_valid_browser_appshot_capture_timeout_ms(*value)
        {
            return error_response(
                "InvalidRequest",
                format!(
                    "browser observe capture_timeout_ms must be between {} and {}",
                    sky_cua_platform::model::BROWSER_APPSHOT_MIN_CAPTURE_TIMEOUT_MS,
                    sky_cua_platform::model::BROWSER_APPSHOT_MAX_CAPTURE_TIMEOUT_MS,
                ),
            );
        }
        crate::browser::mark_bridge_activity();
        if let Err(diagnostic) = &self.browser_control_mode {
            return error_response(&diagnostic.code, &diagnostic.message);
        }
        let Some(runtime) = self.browse_runtime() else {
            return error_response("BrowserControlUnavailable", "Browse is unavailable");
        };
        let Some(context) = context else {
            return error_response(
                "BrowserRequestContextRequired",
                "Browse requests require BrowserRequestContext",
            );
        };
        runtime.observe_mcp_client(&context.provenance);
        if matches!(request, BrowserRequest::Status) {
            let mut report = runtime.status_report().await;
            self.append_browser_control_startup_diagnostics(&mut report);
            return ServiceResponse::Browser {
                response: BrowserResponse::Status { report },
            };
        }
        match runtime.high_level(request, context).await {
            Ok(response) => ServiceResponse::Browser { response },
            Err(diagnostic) => error_response(&diagnostic.code, &diagnostic.message),
        }
    }

    pub(super) fn browse_runtime(&self) -> Option<&crate::browser::BrowserControlRuntime> {
        self.browser_control_runtime.as_deref()
    }
}
