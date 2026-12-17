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
