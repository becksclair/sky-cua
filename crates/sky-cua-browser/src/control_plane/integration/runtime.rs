use super::*;
use sky_cua_platform::Env;

impl BrowserControlRuntime {
    pub fn profile_changed(&self) -> bool {
        self.shared
            .browse
            .get()
            .is_some_and(browse::Adapter::profile_changed)
    }

    /// How long a status request waits for Browse.
    pub const STATUS_TIMEOUT: Duration = browse::CONNECT_TIMEOUT;

    #[cfg(test)]
    pub(crate) fn new() -> Arc<Self> {
        Self::without_recovery_journal(Self::STATUS_TIMEOUT, Env::process())
    }

    pub fn new_with_mode(_: crate::BrowserControlMode, env: Env) -> Arc<Self> {
        let journal = sky_cua_platform::paths::sky_cua_state_dir()
            .map(|path| path.join(super::super::persistence::RECOVERY_JOURNAL_FILE));
        Self::configured(Some(journal), Self::STATUS_TIMEOUT, env)
    }

    /// A runtime that keeps its state in memory. Tests use it so they never
    /// read or write the journal in the user's state directory.
    pub fn without_recovery_journal(status_timeout: Duration, env: Env) -> Arc<Self> {
        Self::configured(None, status_timeout, env)
    }

    fn configured(
        recovery_path: Option<std::io::Result<PathBuf>>,
        status_timeout: Duration,
        env: Env,
    ) -> Arc<Self> {
        let runtime = Self::with_recovery(recovery_path, status_timeout);
        let _ = runtime
            .shared
            .browse
            .set(browse::Adapter::configured(&runtime, env));
        runtime
    }

    #[cfg(test)]
    pub(in crate::control_plane) fn new_with_recovery_path(path: PathBuf) -> Arc<Self> {
        Self::with_recovery(Some(Ok(path)), browse::CONNECT_TIMEOUT)
    }

    fn with_recovery(
        recovery_path: Option<std::io::Result<PathBuf>>,
        status_timeout: Duration,
    ) -> Arc<Self> {
        let limits = QueueLimits::default();
        let generation = fixed_width_daemon_generation();
        let shared = Arc::new(Shared::default());
        let executor = Arc::new(IntegrationExecutor {
            shared: Arc::clone(&shared),
        });
        let (control, path_failure) = match recovery_path {
            Some(Ok(path)) => (
                ControlPlane::recover_persistent(generation.clone(), executor, limits, path),
                None,
            ),
            Some(Err(error)) => (
                ControlPlane::start(generation.clone(), executor, limits),
                Some(error),
            ),
            None => (
                ControlPlane::start(generation.clone(), executor, limits),
                None,
            ),
        };
        if let Some(error) = path_failure {
            control.events.record(
                BrowserControlEventKind::Recovery {
                    state: "recovery_journal_path_unavailable".to_owned(),
                },
                super::introspection::EventContext::default(),
            );
            tracing::warn!(detail = %error, "browser recovery journal path unavailable");
        }
        let runtime = Arc::new(Self {
            generation,
            status_timeout,
            control,
            shared,
        });
        Self::spawn_lease_tick(&runtime);
        runtime
    }

    fn spawn_lease_tick(runtime: &Arc<Self>) {
        let runtime = Arc::downgrade(runtime);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(LEASE_TICK_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await;
            loop {
                interval.tick().await;
                let Some(runtime) = runtime.upgrade() else {
                    break;
                };
                runtime.control.tick(now_ms()).await;
                runtime.prune_released_groups().await;
            }
        });
    }

    pub async fn high_level(
        &self,
        request: BrowserRequest,
        context: BrowserRequestContext,
    ) -> Result<BrowserResponse, DiagnosticEntry> {
        if matches!(request, BrowserRequest::Status) {
            return Err(runtime_diagnostic(
                "BrowserControlStatusLocal",
                "browser status is handled by the daemon without bridge dispatch",
            ));
        }
        let principal = principal_from_mcp(&context);
        let connection_id = context.provenance.connection_id.clone();
        if !self
            .begin_mcp_request(&connection_id, principal.clone())
            .await
        {
            return Err(runtime_diagnostic(
                "BrowserClientDisconnected",
                "browser request arrived after its MCP connection closed",
            ));
        }
        let result = async {
        self.record_mcp_client(&context.provenance);
        self.initialize_ownership_indexes().await;
        let logical_group = logical_group_key(
            &context.logical_identity.session_id,
            context.logical_identity.thread_id.as_deref(),
        );
        let client_id = ClientId(context.provenance.connection_id.clone());
        let browser = self.shared.browse.get().expect("Browse configured before dispatch")
            .browser_id().map_err(|error| runtime_diagnostic("BrowseConfiguration", &error.to_string()))?;
        let tab = high_level_tab_id(&request).map(|id| TabKey::new(browser.clone(), id));
        let group = self.request_group(&principal, &logical_group, &browser).await?;
        let (scope, lease) = match &tab {
            Some(tab) if !matches!(request, BrowserRequest::ClaimTab { .. }) => {
                let owner = self.group_for_tab(&principal, tab, Some(&group.group_id)).await?;
                (OperationScope::Tab(tab.clone()), Some(owner.lease.proof()))
            }
            _ => (OperationScope::BridgeGlobal(browser), None),
        };
        let group_id = Some(group.group_id);
        let reserved_tab = if matches!(request, BrowserRequest::ClaimTab { .. }) {
            if let (Some(tab), Some(group_id)) = (&tab, &group_id) {
                let mut owners = self.shared.tab_owners.lock().await;
                if let Some(owner) = owners.get(tab)
                    && owner != group_id
                {
                    return Err(runtime_diagnostic(
                        "BrowserOwnershipRejected",
                        "tab belongs to another logical browser group; explicit handoff is required",
                    ));
                }
                if owners.contains_key(tab) {
                    None
                } else {
                    owners.insert(tab.clone(), group_id.clone());
                    Some(tab.clone())
                }
            } else {
                None
            }
        } else {
            None
        };
        let identity = BrowserSessionIdentity {
            session_id: context.logical_identity.session_id.clone(),
            thread_id: context.logical_identity.thread_id.clone(),
            turn_id: context
                .logical_identity
                .turn_id
                .clone()
                .unwrap_or_else(|| "browser-control".to_owned()),
        };
        let class = high_level_class(&request);
        let operation_id = OperationId(context.operation_identity.operation_id.clone());
        if let (Some(tab), Some(group_id)) = (&reserved_tab, &group_id) {
            remember_operation_reservation(
                &self.shared,
                operation_id.clone(),
                tab.clone(),
                group_id.clone(),
                principal.clone(),
            )
            .await;
        }
        self.shared.operation_clients.lock().await.insert(operation_id.clone(), connection_id.clone());
        let payload = serde_json::to_string(&IntegrationPayload::HighLevel {
            request: request.clone(),
            identity,
        })
        .expect("browser request serializes");
        let completion_result = self
            .control
            .submit(SubmitOperation {
                operation_id: Some(operation_id.clone()),
                canonical_fingerprint: context.operation_identity.request_id_fingerprint.clone(),
                upstream: UpstreamCorrelation {
                    ingress: "mcp".to_owned(),
                    request_id: Some(context.operation_identity.operation_id.clone()),
                },
                client_id,
                principal: principal.clone(),
                group_id: group_id.clone(),
                lease,
                scope,
                class,
                payload,
                now_ms: now_ms(),
            })
            .await;
        let completion = match completion_result {
            Ok(completion) => completion,
            Err(error) => {
                self.shared.operation_clients.lock().await.remove(&operation_id);
                release_operation_reservation(&self.shared, &operation_id).await;
                return Err(admission_diagnostic(error));
            }
        };
        let certainty = completion.certainty.clone();
        self.shared.operation_clients.lock().await.remove(&operation_id);
        let mut response = match completion_response::<BrowserResponse>(completion) {
            Ok(response) => response,
            Err(error) => {
                release_operation_reservation_if_definitive(
                    &self.shared,
                    &operation_id,
                    &certainty,
                )
                .await;
                return Err(error);
            }
        };
        if context.provenance.caller == BrowserCallerKind::LegacyUnknown
            && let Some(declared) = &context.provenance.declared_caller
        {
            append_response_diagnostic(
                &mut response,
                runtime_diagnostic(
                    "BrowserProvenanceNormalized",
                    &format!(
                        "Unrecognized declared browser caller {declared:?} was normalized to legacy_unknown."
                    ),
                ),
            );
        }
        commit_operation_reservation(&self.shared, &operation_id).await;
        Ok(response)
        }
        .await;
        self.end_mcp_request(&connection_id).await;
        result
    }

    pub async fn status_report(&self) -> BrowserStatusReport {
        let adapter = self
            .shared
            .browse
            .get()
            .expect("Browse configured before discovery");
        // Both Doctor and browser status start a fresh MCP client. Bound
        // the entire report, including scheduler access, with one timer.
        return tokio::time::timeout(self.status_timeout, async {
            let mut report = adapter.probe_status().await;
            let mut snapshot = self.control_plane_snapshot().await;
            snapshot.ready = report
                .available_targets
                .iter()
                .any(|target| target.available);
            report.control_plane = Some(Box::new(snapshot));
            report
        })
        .await
        .unwrap_or_else(|_| {
            crate::browser_status_deadline_exceeded(
                "Browse did not complete discovery and status within the connection deadline.",
            )
        });
    }

    pub async fn cancel_mcp_operation(
        &self,
        connection_id: &str,
        operation_id: &str,
    ) -> Result<CancelResult, DiagnosticEntry> {
        let operation = OperationId(operation_id.to_owned());
        let owner = self
            .shared
            .operation_clients
            .lock()
            .await
            .get(&operation)
            .cloned();
        if owner.as_deref().is_some_and(|owner| owner != connection_id) {
            return Err(runtime_diagnostic(
                "BrowserCancellationRejected",
                "browser operation does not belong to this MCP connection",
            ));
        }
        Ok(self
            .control
            .cancel_for_client(operation, ClientId(connection_id.to_owned()))
            .await)
    }

    pub async fn mcp_client_disconnected(&self, connection_id: &str) {
        self.record_client_closed(connection_id);
        let release_now = {
            let mut lifecycle = self.shared.mcp_connections.lock().await;
            lifecycle.closed.insert(connection_id.to_owned());
            lifecycle
                .active_requests
                .get(connection_id)
                .copied()
                .unwrap_or(0)
                == 0
        };
        if release_now {
            self.release_connection_principals(connection_id).await;
        }
    }

    pub(in crate::control_plane) async fn begin_mcp_request(
        &self,
        connection_id: &str,
        principal: Principal,
    ) -> bool {
        let mut lifecycle = self.shared.mcp_connections.lock().await;
        if lifecycle.closed.contains(connection_id) {
            return false;
        }
        *lifecycle
            .active_requests
            .entry(connection_id.to_owned())
            .or_default() += 1;
        self.register_principal_connection(connection_id, principal)
            .await;
        true
    }

    pub(in crate::control_plane) async fn end_mcp_request(&self, connection_id: &str) {
        let release_now = {
            let mut lifecycle = self.shared.mcp_connections.lock().await;
            let remaining = lifecycle
                .active_requests
                .get(connection_id)
                .copied()
                .unwrap_or(0)
                .saturating_sub(1);
            if remaining == 0 {
                lifecycle.active_requests.remove(connection_id);
            } else {
                lifecycle
                    .active_requests
                    .insert(connection_id.to_owned(), remaining);
            }
            remaining == 0 && lifecycle.closed.contains(connection_id)
        };
        if release_now {
            self.release_connection_principals(connection_id).await;
        }
    }

    pub(in crate::control_plane) async fn control_plane_snapshot(
        &self,
    ) -> BrowserControlPlaneSnapshot {
        let scheduler = self.control.snapshot().await;
        let mut clients = self
            .shared
            .clients
            .read()
            .expect("client registry poisoned")
            .values()
            .cloned()
            .collect::<Vec<_>>();
        clients.sort_by(|left, right| left.connection_id.cmp(&right.connection_id));
        let client_count = u32::try_from(clients.len()).unwrap_or(u32::MAX);
        let clients_omitted =
            u32::try_from(clients.len().saturating_sub(CLIENT_RESULT_LIMIT)).unwrap_or(u32::MAX);
        clients.truncate(CLIENT_RESULT_LIMIT);
        BrowserControlPlaneSnapshot {
            protocol_version: BROWSER_CONTROL_PROTOCOL_VERSION,
            daemon_generation: self.generation.clone(),
            migration_mode: BrowserMigrationMode::Browse,
            ready: false,
            client_count,
            clients,
            clients_omitted,
            scheduler,
            events: self.control.events.snapshot(),
        }
    }

    pub(in crate::control_plane) fn record_mcp_client(&self, provenance: &BrowserCallerProvenance) {
        let client_info_label = provenance
            .client_info
            .as_ref()
            .map(|info| bounded_label(&format!("{}/{}", info.name, info.version)));
        let client_info = provenance
            .client_info
            .as_ref()
            .map(|info| BrowserMcpClientInfo {
                name: bounded_label(&info.name),
                version: bounded_label(&info.version),
                title: info.title.as_deref().map(bounded_label),
            });
        let result = self.record_client_open(BrowserControlClientSummary {
            connection_id: provenance.connection_id.clone(),
            ingress: "mcp".to_owned(),
            surface: BrowserClientSurface::McpTools,
            caller: provenance.caller,
            provenance_source: provenance.source,
            declared_label: provenance.declared_caller.as_deref().map(bounded_label),
            client_info_label,
            client_info,
        });
        if result.is_err() {
            tracing::warn!(
                connection_id = %provenance.connection_id,
                "MCP browser connection attempted to change caller provenance"
            );
        }
    }

    pub fn observe_mcp_client(&self, provenance: &BrowserCallerProvenance) {
        self.record_mcp_client(provenance);
    }

    pub(in crate::control_plane) fn record_raw_client_open(
        &self,
        provenance: &BrowserCallerProvenance,
    ) -> Result<(), String> {
        let client_info_label = provenance
            .client_info
            .as_ref()
            .map(|info| bounded_label(&format!("{}/{}", info.name, info.version)));
        let client = BrowserControlClientSummary {
            connection_id: provenance.connection_id.clone(),
            ingress: "raw_native_pipe".to_owned(),
            surface: BrowserClientSurface::NodeReplBrowserApi,
            caller: provenance.caller,
            provenance_source: provenance.source,
            declared_label: provenance.declared_caller.as_deref().map(bounded_label),
            client_info_label,
            client_info: provenance
                .client_info
                .as_ref()
                .map(|info| BrowserMcpClientInfo {
                    name: bounded_label(&info.name),
                    version: bounded_label(&info.version),
                    title: info.title.as_deref().map(bounded_label),
                }),
        };
        self.record_client_open(client)
            .map(|_| ())
            .map_err(|()| "raw browser connection attempted to change caller provenance".to_owned())
    }

    fn record_client_open(&self, client: BrowserControlClientSummary) -> Result<bool, ()> {
        let ingress = client.ingress.clone();
        let inserted = {
            let mut clients = self
                .shared
                .clients
                .write()
                .expect("client registry poisoned");
            match clients.get(&client.connection_id) {
                Some(existing) if existing == &client => false,
                Some(_) => return Err(()),
                None => {
                    clients.insert(client.connection_id.clone(), client.clone());
                    true
                }
            }
        };
        if inserted {
            self.control.events.record(
                BrowserControlEventKind::ClientState {
                    state: format!("{ingress}_connected"),
                    client,
                },
                super::introspection::EventContext::default(),
            );
        }
        Ok(inserted)
    }

    pub(in crate::control_plane) fn record_client_closed(&self, connection_id: &str) {
        if let Some(client) = self
            .shared
            .clients
            .write()
            .expect("client registry poisoned")
            .remove(connection_id)
        {
            let ingress = client.ingress.clone();
            self.control.events.record(
                BrowserControlEventKind::ClientState {
                    state: format!("{ingress}_disconnected"),
                    client,
                },
                super::introspection::EventContext::default(),
            );
        }
    }

    pub(in crate::control_plane) async fn initialize_ownership_indexes(&self) {
        let mut initialized = self.shared.ownership_indexes_initialized.lock().await;
        if *initialized {
            return;
        }
        self.reconcile_tab_owners().await;
        *initialized = true;
    }

    pub(in crate::control_plane) async fn reconcile_tab_owners(&self) {
        let groups = self.control.groups().await;
        let active_groups = groups
            .iter()
            .filter(|group| !matches!(group.admission, super::GroupAdmission::Released))
            .map(|group| group.group_id.clone())
            .collect::<HashSet<_>>();
        let authoritative = authoritative_tab_owners(groups);
        let mut owners = self.shared.tab_owners.lock().await;
        // Keep in-flight claim/open reservations for active groups even before
        // the returned tab has been committed to group membership. Admission
        // and completion paths remove failed reservations explicitly.
        owners.retain(|_, group_id| active_groups.contains(group_id));
        owners.extend(authoritative);
    }

    pub(in crate::control_plane) async fn prune_released_groups(&self) {
        let pruned = self.control.prune_released().await;
        if !pruned.is_empty() {
            let pruned = pruned.into_iter().collect::<HashSet<_>>();
            if let Some(adapter) = self.shared.browse.get() {
                adapter.forget(&pruned).await;
            }
            self.shared
                .groups
                .lock()
                .await
                .retain(|_, group_id| !pruned.contains(group_id));
        }
        self.reconcile_tab_owners().await;
    }

    #[cfg(test)]
    pub(in crate::control_plane) async fn has_logical_group_index(
        &self,
        group_id: &GroupId,
    ) -> bool {
        self.shared
            .groups
            .lock()
            .await
            .values()
            .any(|indexed| indexed == group_id)
    }

    pub(in crate::control_plane) async fn register_principal_connection(
        &self,
        connection_id: &str,
        principal: Principal,
    ) {
        self.shared
            .connection_principals
            .lock()
            .await
            .entry(connection_id.to_owned())
            .or_default()
            .insert(principal.id.clone(), principal.clone());
        self.shared
            .principal_connections
            .lock()
            .await
            .entry(principal.id.clone())
            .or_default()
            .insert(connection_id.to_owned());
    }

    pub(in crate::control_plane) async fn release_connection_principals(
        &self,
        connection_id: &str,
    ) {
        let principals = self
            .shared
            .connection_principals
            .lock()
            .await
            .remove(connection_id)
            .unwrap_or_default();
        for (principal_id, principal) in principals {
            let should_disconnect = {
                let mut references = self.shared.principal_connections.lock().await;
                let Some(connections) = references.get_mut(&principal_id) else {
                    continue;
                };
                connections.remove(connection_id);
                if connections.is_empty() {
                    references.remove(&principal_id);
                    true
                } else {
                    false
                }
            };
            if should_disconnect {
                self.control.disconnect(principal, now_ms()).await;
            }
        }
    }

    pub(super) async fn request_group(
        &self,
        principal: &Principal,
        logical_group: &str,
        browser: &BrowserInstanceId,
    ) -> Result<super::GroupSnapshot, DiagnosticEntry> {
        let group = self.default_group(principal, logical_group, browser).await;
        if group.admission == GroupAdmission::Suspended
            && let Some(adapter) = self.shared.browse.get()
        {
            return adapter
                .resume(&self.control, &group, principal)
                .await
                .map_err(|error| runtime_diagnostic("BrowseRecoveryFailed", &error.to_string()));
        }
        Ok(group)
    }

    pub(in crate::control_plane) async fn default_group(
        &self,
        principal: &Principal,
        logical_group: &str,
        browser: &BrowserInstanceId,
    ) -> super::GroupSnapshot {
        let key = (
            principal.id.clone(),
            logical_group.to_owned(),
            browser.0.clone(),
        );
        let existing = self.shared.groups.lock().await.get(&key).cloned();
        let group_id = existing.unwrap_or_else(|| {
            GroupId(format!(
                "default:{}:{}:{}",
                principal.id, logical_group, browser.0
            ))
        });
        if let Ok(group) = self.control.group(group_id.clone()).await {
            self.shared
                .groups
                .lock()
                .await
                .insert(key, group_id.clone());
            if group.admission == GroupAdmission::Suspended {
                return group;
            }
            if matches!(group.admission, super::GroupAdmission::Released) {
                self.remove_released_group_ownership(&group_id, &group)
                    .await;
                return self
                    .control
                    .create_group(group_id, browser.clone(), principal.clone(), now_ms())
                    .await;
            }
            if let Ok(lease) = self
                .control
                .renew(group.lease.proof(), principal.clone(), now_ms())
                .await
            {
                return super::GroupSnapshot { lease, ..group };
            }
            return group;
        }
        let group = self
            .control
            .create_group(
                group_id.clone(),
                browser.clone(),
                principal.clone(),
                now_ms(),
            )
            .await;
        self.shared.groups.lock().await.insert(key, group_id);
        group
    }

    pub(in crate::control_plane) async fn group_for_tab(
        &self,
        principal: &Principal,
        tab: &TabKey,
        expected_group: Option<&GroupId>,
    ) -> Result<super::GroupSnapshot, DiagnosticEntry> {
        let group_id = self
            .shared
            .tab_owners
            .lock()
            .await
            .get(tab)
            .cloned()
            .ok_or_else(|| {
                runtime_diagnostic(
                    "BrowserOwnershipRequired",
                    "tab must be opened or claimed by this caller before use",
                )
            })?;
        let group = self
            .control
            .group(group_id)
            .await
            .map_err(group_diagnostic)?;
        if expected_group.is_some_and(|expected| expected != &group.group_id) {
            return Err(runtime_diagnostic(
                "BrowserOwnershipRejected",
                "tab belongs to another logical browser group; explicit handoff is required",
            ));
        }
        if group.lease.principal != *principal {
            return Err(runtime_diagnostic(
                "BrowserOwnershipRejected",
                "tab belongs to another browser principal",
            ));
        }
        Ok(group)
    }
}
