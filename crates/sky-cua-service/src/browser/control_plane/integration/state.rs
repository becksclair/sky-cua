use super::*;

#[derive(Default)]
pub(in crate::browser::control_plane) struct Shared {
    pub(super) browse: std::sync::OnceLock<browse::Adapter>,
    pub(super) groups: Mutex<HashMap<(String, String, String), GroupId>>,
    pub(in crate::browser::control_plane) tab_owners: Mutex<HashMap<TabKey, GroupId>>,
    pub(super) ownership_indexes_initialized: Mutex<bool>,
    pub(super) operation_clients: Mutex<HashMap<OperationId, String>>,
    pub(in crate::browser::control_plane) connections:
        Mutex<HashMap<String, (Principal, crate::codex_browser_compat::CodexOutbound)>>,
    pub(in crate::browser::control_plane) connection_principals:
        Mutex<HashMap<String, HashMap<String, Principal>>>,
    pub(in crate::browser::control_plane) principal_connections:
        Mutex<HashMap<String, HashSet<String>>>,
    pub(in crate::browser::control_plane) mcp_connections: Mutex<McpConnectionLifecycle>,
    pub(in crate::browser::control_plane) operation_reservations:
        Mutex<HashMap<OperationId, OperationReservation>>,
    pub(in crate::browser::control_plane) clients:
        RwLock<HashMap<String, BrowserControlClientSummary>>,
}

#[derive(Default)]
pub(in crate::browser::control_plane) struct McpConnectionLifecycle {
    pub(in crate::browser::control_plane) closed: HashSet<String>,
    pub(in crate::browser::control_plane) active_requests: HashMap<String, usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::browser::control_plane) struct OperationReservation {
    pub(in crate::browser::control_plane) tab: TabKey,
    pub(in crate::browser::control_plane) group_id: GroupId,
    pub(in crate::browser::control_plane) principal: Principal,
}

#[derive(Clone)]
pub(in crate::browser::control_plane) struct IntegrationExecutor {
    pub(in crate::browser::control_plane) shared: Arc<Shared>,
}

pub(crate) struct BrowserControlRuntime {
    pub(super) generation: String,
    pub(super) status_timeout: Duration,
    pub(in crate::browser::control_plane) control: ControlPlane,
    pub(in crate::browser::control_plane) shared: Arc<Shared>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(in crate::browser::control_plane) enum IntegrationPayload {
    HighLevel {
        request: BrowserRequest,
        identity: BrowserSessionIdentity,
    },
    Raw {
        method: String,
        params: Value,
    },
}
