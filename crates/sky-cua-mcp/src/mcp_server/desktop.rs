//! Each MCP connection has its own request IDs. Resolve an ID to the
//! original token synchronously, before dispatching or cancelling any work.
use super::{Arc, HashMap, JsonRpcRequestId, Mutex, Result, ServiceRequest, Value};
use crate::mcp_tools::{DaemonClient, DesktopObservationCache, McpService};
use sky_cua_platform::model::{CuaCancellation, MAC_BACKGROUND_ONLY_V1, ServiceResponse};

#[derive(Clone, Default)]
pub(super) struct Calls {
    active: Arc<Mutex<HashMap<JsonRpcRequestId, Arc<CuaCancellation>>>>,
    observations: Arc<DesktopObservationCache>,
}

impl Calls {
    pub(super) fn prepare<S: DaemonClient>(
        &self,
        service: S,
        message: &Value,
        connection: &str,
    ) -> Call<S> {
        let id = JsonRpcRequestId::from_value(message.get("id"));
        let cancel = Arc::new(CuaCancellation::new());
        if let Some(id) = &id {
            self.active
                .lock()
                .unwrap()
                .insert(id.clone(), cancel.clone());
        }
        Call {
            service,
            connection: connection.to_owned(),
            calls: self.clone(),
            id,
            cancel,
        }
    }

    pub(super) fn cancel(&self, notification: &Value) {
        if let Some(id) = JsonRpcRequestId::from_value(notification.pointer("/params/requestId"))
            && let Some(cancel) = self.active.lock().unwrap().get(&id)
        {
            cancel.cancel();
        }
    }
}

pub(super) struct Call<S> {
    service: S,
    connection: String,
    calls: Calls,
    id: Option<JsonRpcRequestId>,
    cancel: Arc<CuaCancellation>,
}

impl<S> Drop for Call<S> {
    fn drop(&mut self) {
        if let Some(id) = &self.id {
            let mut active = self.calls.active.lock().unwrap();
            if active.get(id).is_some_and(|c| Arc::ptr_eq(c, &self.cancel)) {
                active.remove(id);
            }
        }
    }
}

impl<S: DaemonClient> McpService for Call<S> {
    fn mac_session(&self) -> Option<String> {
        Some(format!("mcp-{}", self.connection))
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled() || self.service.reader_gone()
    }

    fn desktop_observations(&self) -> Option<&DesktopObservationCache> {
        Some(&self.calls.observations)
    }

    fn call_cancellable_read(&self, request: &ServiceRequest) -> Result<ServiceResponse> {
        self.service
            .call_mcp_action(request, self.cancel.clone(), &[])
    }

    fn call(&self, request: &ServiceRequest) -> Result<ServiceResponse> {
        if matches!(request, ServiceRequest::MacGuidance { .. }) {
            return self.service.call_mcp_action(
                request,
                self.cancel.clone(),
                &[sky_cua_platform::model::MAC_GUIDANCE_V1],
            );
        }
        if matches!(request, ServiceRequest::MacOperatorSession { .. }) {
            return self.service.call_mcp_action(
                request,
                self.cancel.clone(),
                &[
                    sky_cua_platform::model::MAC_OPERATOR_SESSION_V1,
                    "turn.cancel",
                ],
            );
        }
        if let ServiceRequest::MacSequence { .. } = request {
            return self.service.call_mcp_action(
                request,
                self.cancel.clone(),
                &[
                    "mac.sequence.v1",
                    sky_cua_platform::model::MAC_EFFECT_V1,
                    "mac.press",
                    "turn.cancel",
                ],
            );
        }
        if let ServiceRequest::MacAction {
            effect: Some(_), ..
        } = request
        {
            return self.service.call_mcp_action(
                request,
                self.cancel.clone(),
                &[
                    sky_cua_platform::model::MAC_EFFECT_V1,
                    "mac.press",
                    "turn.cancel",
                ],
            );
        }
        if let ServiceRequest::MacAction {
            operation: sky_cua_platform::model::MacOperation::Press { .. },
            ..
        } = request
        {
            return self.service.call_mcp_action(
                request,
                self.cancel.clone(),
                &["mac.press", "turn.cancel"],
            );
        }
        if let ServiceRequest::MacAction {
            operation: sky_cua_platform::model::MacOperation::DragBetween { .. },
            ..
        } = request
        {
            return self.service.call_mcp_action(
                request,
                self.cancel.clone(),
                &["mac.drag_between.v1", "turn.cancel"],
            );
        }
        if let ServiceRequest::ExecuteAction { request } = request {
            let mut request = request.clone();
            let background_only = request
                .arguments
                .as_object_mut()
                .and_then(|args| args.remove("background_only"))
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or(false);
            self.service.call_mcp_action(
                &ServiceRequest::McpAction {
                    request,
                    background_only,
                },
                self.cancel.clone(),
                if background_only {
                    &[MAC_BACKGROUND_ONLY_V1]
                } else {
                    &[]
                },
            )
        } else if matches!(
            request,
            ServiceRequest::ActivateWindow {
                background_only: true,
                ..
            }
        ) {
            self.service
                .call_mcp_action(request, self.cancel.clone(), &[MAC_BACKGROUND_ONLY_V1])
        } else {
            self.service.call(request)
        }
    }

    fn is_isolated(&self) -> bool {
        self.service.is_isolated()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use sky_cua_platform::model::{
        CuaRequestContext, MAC_GUIDANCE_V1, MacGuidanceAction, MacGuidanceCaptureProtection,
        MacGuidanceHostState, MacGuidanceOp, MacGuidanceResult, MacGuidanceTiming,
    };

    use super::*;

    #[derive(Clone, Default)]
    struct RecordingDaemon {
        capabilities_requested: Arc<Mutex<Vec<Vec<String>>>>,
    }

    impl McpService for RecordingDaemon {
        fn call(&self, _request: &ServiceRequest) -> Result<ServiceResponse> {
            unreachable!("guidance must use call_mcp_action for capability negotiation")
        }
    }

    impl DaemonClient for RecordingDaemon {
        fn call_mcp_action(
            &self,
            request: &ServiceRequest,
            _cancel: Arc<CuaCancellation>,
            required_capabilities: &[&str],
        ) -> Result<ServiceResponse> {
            self.capabilities_requested.lock().unwrap().push(
                required_capabilities
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect(),
            );
            let ServiceRequest::MacGuidance { context, .. } = request else {
                panic!("expected MacGuidance request");
            };
            Ok(ServiceResponse::MacGuidance {
                session_id: context.session_id.clone(),
                turn_id: context.turn_id.clone(),
                result: Box::new(MacGuidanceResult {
                    op: MacGuidanceOp::Status,
                    accepted: true,
                    session_id: None,
                    caller_token: None,
                    generation: None,
                    capabilities: None,
                    capture_protection: MacGuidanceCaptureProtection::None,
                    host: MacGuidanceHostState::default(),
                    marks: Vec::new(),
                    timing: MacGuidanceTiming::default(),
                    diagnostics: Vec::new(),
                }),
            })
        }

        fn reader_gone(&self) -> bool {
            false
        }
    }

    #[test]
    fn mac_guidance_negotiates_only_guidance_capability() {
        let daemon = RecordingDaemon::default();
        let calls = Calls::default();
        let call = calls.prepare(daemon.clone(), &serde_json::json!({"id": 1}), "conn-1");
        let request = ServiceRequest::MacGuidance {
            context: CuaRequestContext {
                session_id: "mcp-conn-1".to_string(),
                turn_id: "t1".to_string(),
                appshot_id: None,
                deadline_ms: None,
            },
            action: Box::new(MacGuidanceAction::Status {
                session_id: None,
                caller_token: None,
            }),
        };
        let reply = call.call(&request).expect("mac guidance call");
        assert!(matches!(reply, ServiceResponse::MacGuidance { .. }));
        assert_eq!(
            *daemon.capabilities_requested.lock().unwrap(),
            vec![vec![MAC_GUIDANCE_V1.to_string()]]
        );
    }
}
