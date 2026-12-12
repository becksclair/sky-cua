use super::*;

#[async_trait]
impl CodexBrowserBackend for BrowserControlRuntime {
    fn daemon_generation(&self) -> String {
        self.generation.clone()
    }

    async fn connection_opened(
        &self,
        connection: CodexConnectionContext,
        outbound: crate::codex_browser_compat::CodexOutbound,
    ) -> Result<(), CodexBackendReply> {
        let principal = Principal::new(
            format!("codex:{}", connection.connection_id),
            connection.peer_uid,
        );
        self.shared
            .connections
            .lock()
            .await
            .insert(connection.connection_id, (principal, outbound));
        Ok(())
    }

    async fn request(&self, request: CodexNormalizedRequest) -> CodexBackendReply {
        match self.raw_request(request).await {
            Ok(value) => CodexBackendReply::Result(value),
            Err(message) => match message.strip_prefix("__SKY_CUA_UPSTREAM_ERROR__") {
                Some(encoded) => serde_json::from_str(encoded)
                    .map(CodexBackendReply::Error)
                    .unwrap_or_else(|_| backend_error(message)),
                None => backend_error(message),
            },
        }
    }

    async fn caller_lifecycle(
        &self,
        lifecycle: CodexCallerLifecycle,
        request: CodexNormalizedRequest,
    ) -> CodexBackendReply {
        let connections = self.shared.connections.lock().await;
        if !connections.contains_key(&request.connection.connection_id) {
            return backend_error("unknown raw browser connection".to_owned());
        }
        if let Err(message) = self.record_raw_client_open(&request.caller_provenance) {
            return backend_error(message);
        }
        drop(connections);
        self.control.events.record(
            BrowserControlEventKind::Lifecycle {
                state: format!("raw_lifecycle_{lifecycle:?}").to_lowercase(),
            },
            super::super::introspection::EventContext::default(),
        );
        // Caller cleanup ends its groups. The connection lease lasts until EOF.
        let principal = self
            .shared
            .connections
            .lock()
            .await
            .get(&request.connection.connection_id)
            .map(|_| principal_from_raw(&request));
        if let Some(principal) = principal {
            self.register_principal_connection(
                &request.connection.connection_id,
                principal.clone(),
            )
            .await;
            let logical_group = logical_group_key(
                request
                    .logical_identity
                    .session_id
                    .as_deref()
                    .unwrap_or(&request.connection.connection_id),
                request.logical_identity.thread_id.as_deref(),
            );
            let group_ids = self
                .shared
                .groups
                .lock()
                .await
                .iter()
                .filter(|((owner, logical, _), _)| {
                    owner == &principal.id && logical == &logical_group
                })
                .map(|(_, group)| group.clone())
                .collect::<Vec<_>>();
            for group_id in group_ids {
                if let Ok(group) = self
                    .control
                    .end_group(group_id.clone(), principal.clone())
                    .await
                {
                    self.remove_released_group_ownership(&group_id, &group)
                        .await;
                }
            }
        }
        CodexBackendReply::Result(Value::Bool(true))
    }

    async fn client_message(&self, _: &str, _: Value) {}

    async fn cancel_or_detach(&self, connection_id: &str, operation_id: &str) {
        let _ = self
            .control
            .cancel_for_client(
                OperationId(operation_id.to_owned()),
                ClientId(connection_id.to_owned()),
            )
            .await;
    }

    async fn connection_closed(&self, connection_id: &str) {
        self.record_client_closed(connection_id);
        self.shared.connections.lock().await.remove(connection_id);
        self.release_connection_principals(connection_id).await;
    }
}

impl BrowserControlRuntime {
    pub(in crate::browser::control_plane) async fn remove_released_group_ownership(
        &self,
        group_id: &GroupId,
        group: &super::super::GroupSnapshot,
    ) {
        if matches!(group.admission, super::super::GroupAdmission::Released) {
            if let Some(adapter) = self.shared.browse.get() {
                adapter.forget(&HashSet::from([group_id.clone()])).await;
            }
            self.shared
                .tab_owners
                .lock()
                .await
                .retain(|_, owner| owner != group_id);
        }
    }

    async fn raw_request(&self, request: CodexNormalizedRequest) -> Result<Value, String> {
        // Codex compatibility requests bypass ServiceDaemon::handle_browser,
        // so mark them explicitly. Otherwise an active canonical bridge can
        // hit the daemon's five-minute idle exit during Browser discovery.
        crate::browser::mark_bridge_activity();
        let connection_id = request.connection.connection_id.clone();
        let connections = self.shared.connections.lock().await;
        if !connections.contains_key(&connection_id) {
            return Err("unknown raw browser connection".to_owned());
        }
        self.record_raw_client_open(&request.caller_provenance)?;
        drop(connections);
        self.initialize_ownership_indexes().await;
        let browser = self
            .shared
            .browse
            .get()
            .expect("Browse configured before dispatch")
            .validate_raw(&request)
            .map_err(|error| error.to_string())?;
        let connections = self.shared.connections.lock().await;
        if !connections.contains_key(&connection_id) {
            return Err("raw browser connection closed before ownership".to_owned());
        }
        let principal = principal_from_raw(&request);
        self.register_principal_connection(&connection_id, principal.clone())
            .await;
        drop(connections);
        let tab = match &request.scope {
            CodexOperationScope::Tab(id) => Some(TabKey::new(browser.clone(), id)),
            _ => None,
        };
        let discovery = matches!(
            request.method.as_str(),
            "getInfo" | "getTabs" | "getUserTabs"
        );
        let membership_add = matches!(
            request.method.as_str(),
            "create"
                | "createTab"
                | "open"
                | "openTab"
                | "claim"
                | "claimTab"
                | "claimUserTab"
                | "attach"
        );
        let logical_group = logical_group_key(
            request
                .logical_identity
                .session_id
                .as_deref()
                .unwrap_or(&connection_id),
            request.logical_identity.thread_id.as_deref(),
        );
        let group = self
            .request_group(&principal, &logical_group, &browser)
            .await
            .map_err(|error| error.message)?;
        if !self
            .shared
            .connections
            .lock()
            .await
            .contains_key(&connection_id)
        {
            self.abort_closed_codex_request(&connection_id, &principal)
                .await;
            return Err("raw browser connection closed before dispatch".to_owned());
        }
        let reserved_tab = if membership_add {
            if let Some(tab) = &tab {
                let mut owners = self.shared.tab_owners.lock().await;
                if let Some(owner) = owners.get(tab)
                    && owner != &group.group_id
                {
                    return Err(
                        "tab belongs to another logical browser group; explicit handoff is required"
                            .to_owned(),
                    );
                }
                if owners.contains_key(tab) {
                    None
                } else {
                    owners.insert(tab.clone(), group.group_id.clone());
                    Some(tab.clone())
                }
            } else {
                None
            }
        } else {
            None
        };
        let lease = if let Some(tab) = &tab {
            if membership_add {
                None
            } else {
                Some(
                    self.group_for_tab(&principal, tab, Some(&group.group_id))
                        .await
                        .map_err(|error| error.message)?
                        .lease
                        .proof(),
                )
            }
        } else {
            None
        };
        let scope = if discovery || membership_add {
            OperationScope::BridgeGlobal(browser.clone())
        } else {
            match tab.clone() {
                Some(tab) => OperationScope::Tab(tab),
                None => OperationScope::BridgeGlobal(browser.clone()),
            }
        };
        let operation_id = OperationId(request.operation_id.clone());
        if let Some(tab) = &reserved_tab {
            remember_operation_reservation(
                &self.shared,
                operation_id.clone(),
                tab.clone(),
                group.group_id.clone(),
                principal.clone(),
            )
            .await;
        }
        let payload = serde_json::to_string(&IntegrationPayload::Raw {
            method: request.method.clone(),
            params: request.params.clone(),
        })
        .expect("raw payload serializes");
        let completion_result = self
            .control
            .submit(SubmitOperation {
                operation_id: Some(operation_id.clone()),
                canonical_fingerprint: request.canonical_fingerprint,
                upstream: UpstreamCorrelation {
                    ingress: "codex".to_owned(),
                    request_id: Some(request.upstream_id.to_string()),
                },
                client_id: ClientId(connection_id.clone()),
                principal: principal.clone(),
                group_id: Some(group.group_id.clone()),
                lease,
                scope,
                class: codex_class(request.class),
                payload,
                now_ms: now_ms(),
            })
            .await;
        let completion = match completion_result {
            Ok(completion) => completion,
            Err(error) => {
                release_operation_reservation(&self.shared, &operation_id).await;
                return Err(format!("browser admission rejected: {error:?}"));
            }
        };
        let certainty = completion.certainty.clone();
        let value: Value = match completion_response(completion) {
            Ok(value) => value,
            Err(error) => {
                release_operation_reservation_if_definitive(
                    &self.shared,
                    &operation_id,
                    &certainty,
                )
                .await;
                return Err(error.message);
            }
        };
        commit_operation_reservation(&self.shared, &operation_id).await;
        Ok(value)
    }

    pub(in crate::browser::control_plane) async fn abort_closed_codex_request(
        &self,
        connection_id: &str,
        principal: &Principal,
    ) {
        self.release_connection_principals(connection_id).await;
        let still_referenced = self
            .shared
            .principal_connections
            .lock()
            .await
            .get(&principal.id)
            .is_some_and(|connections| !connections.is_empty());
        if !still_referenced {
            // A close can race between the default-group lookup and renewal.
            // Re-apply disconnect after the liveness check so that late
            // renewal cannot reactivate an orphan lease.
            self.control.disconnect(principal.clone(), now_ms()).await;
        }
    }
}

fn principal_from_raw(request: &CodexNormalizedRequest) -> Principal {
    let session_id = request
        .logical_identity
        .session_id
        .as_deref()
        .filter(|session_id| !session_id.is_empty())
        .unwrap_or(&request.connection.connection_id);
    Principal::new(
        format!(
            "raw:{}:session:{session_id}",
            caller_name(request.caller_provenance.caller)
        ),
        request.connection.peer_uid,
    )
}
