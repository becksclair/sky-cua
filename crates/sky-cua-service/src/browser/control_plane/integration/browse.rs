//! OpenCode Browse is a scheduler executor, never a CDP transport. Both
//! ingresses use the same lease checks, tab bindings and ref generations.
use super::super::DispatchOperation;
use super::*;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use sky_cua_platform::{
    config::{BrowserControlConfig, load_machine_config},
    model::*,
};
use std::{
    sync::{LazyLock, Weak},
    time::Instant,
};
use uuid::Uuid;

mod high_level;
mod mcp;
mod page;

use mcp::Client;
use page::Observation;

pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

static MATRIX: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packages/browser-use/fixtures/browse.json"
    )))
    .expect("validated Browse contract")
});

pub(super) struct Adapter {
    runtime: Weak<BrowserControlRuntime>,
    config: Result<BrowserControlConfig, String>,
    bindings: Mutex<HashMap<String, Binding>>,
}

struct Binding {
    created: Instant,
    group: GroupId,
    target: Option<String>,
    observation: Option<Observation>,
}

impl Binding {
    fn new(group: &GroupId, tab: &Tab) -> Self {
        Self {
            created: Instant::now(),
            group: group.clone(),
            target: Some(tab.target.clone()),
            observation: None,
        }
    }
}

struct Session {
    started: Instant,
    seen: HashSet<String>,
    client: Client,
    browser: String,
    name: String,
    version: String,
    relay: String,
    targets: Vec<Value>,
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .with_context(|| format!("Missing Browse field {key}"))
}

// Browse can reuse a numeric tab id across origins. An agent's chosen
// name is never evidence that a user loan with that number still exists.
fn tab_handle(row: &Value) -> Result<Option<String>> {
    if row["lent"].as_bool().context("Missing tab origin")? {
        let number = row["tab"].as_i64().context("Invalid tab number")?;
        return Ok(Some(format!("lent-{number}")));
    }
    Ok(row["id"]
        .as_str()
        .filter(|id| id.starts_with("sky-"))
        .map(str::to_owned))
}

fn available(client: &Client, spec: &Value) -> bool {
    spec["support"] != "unavailable"
        && spec["tools"].as_array().is_some_and(|tools| {
            tools
                .iter()
                .all(|tool| client.tools.contains(tool.as_str().unwrap()))
        })
}

fn supported(client: &Client, surface: &str) -> Vec<String> {
    MATRIX[surface]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, spec)| available(client, spec))
        .map(|(key, _)| key.clone())
        .collect()
}

impl Session {
    async fn connect(config: &BrowserControlConfig) -> Result<Self> {
        ensure!(
            config
                .browse_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty())
                && config
                    .browse_name
                    .as_deref()
                    .is_some_and(|name| !name.trim().is_empty()),
            "Set [browser_control].browse_id and browse_name to the exact paired profile id and name from Browse status"
        );
        let binary = config.browse_binary.as_deref().unwrap_or("browse");
        ensure!(
            binary == "browse" || std::path::Path::new(binary).is_absolute(),
            "browse_binary must be an absolute path"
        );
        let started = Instant::now();
        let mut client = Client::connect(binary).await?;
        let status = client.call("status", json!({}), false).await?;
        let profile = select_profile(config, &status)?;
        let browser = field(profile, "id")?.to_owned();
        let name = field(profile, "name")?.to_owned();
        let version = field(profile, "version")?.to_owned();
        let relay = field(&status["relay"], "instanceId")?.to_owned();
        let targets = status["tabs"]
            .as_array()
            .context("Missing Browse targets")?
            .clone();
        Ok(Self {
            started,
            seen: HashSet::new(),
            client,
            browser,
            name,
            version,
            relay,
            targets,
        })
    }

    fn confirms_absence(&self, id: &str) -> bool {
        id.rsplit_once('-')
            .is_some_and(|(handle, _)| !self.seen.contains(handle))
    }

    fn info(&self) -> Value {
        let commands = supported(&self.client, "commands");
        let mut tab = Vec::new();
        if self.client.tools.contains("handoff") {
            tab.push(json!({"id":"browserAuth","description":"Ask the user to take over this tab with {message} and wait for Continue"}));
        }
        json!({"id":format!("browse:{}",self.browser),"name":self.name,"type":"extension",
            "metadata":{"provider":"browse","skyCuaBridgeTransport":"opencode_browse","browserInstanceId":self.browser,
                "profile":self.name,"extensionVersion":self.version,"cliVersion":self.client.version,"relayInstanceId":self.relay},
            "commands":commands,"mcp":supported(&self.client,"mcp"),"capabilities":{"tab":tab,"browser":[]}})
    }

    async fn tabs(&mut self) -> Result<Vec<Tab>> {
        let list = self
            .client
            .call("tabs", json!({"action":"list"}), false)
            .await?;
        let mut tabs = Vec::new();
        let rows = list["tabs"].as_array().context("Missing Browse tab list")?;
        // Never infer revocation from one side of a racing status/list pair.
        for row in self.targets.iter().chain(rows) {
            if row["browser"] == self.browser
                && let Some(handle) = tab_handle(row)?
            {
                self.seen.insert(handle);
            }
        }
        for row in rows {
            if row["browser"] != self.browser {
                continue;
            }
            let Some(handle) = tab_handle(row)? else {
                continue;
            };
            let Some(status) = self.targets.iter().find(|t| {
                t["browser"] == self.browser
                    && t["tab"] == row["tab"]
                    && t["id"] == row["id"]
                    && t["lent"] == row["lent"]
            }) else {
                continue;
            };
            let target = field(status, "targetId")?.to_owned();
            let lent = row["lent"].as_bool().context("Missing tab origin")?;
            let number = row["tab"].as_i64().context("Invalid tab number")?;
            // The scheduler journals only public ids. Bind them to the live
            // profile and target so a reused Browse number or slug cannot inherit a lease.
            let fingerprint = format!(
                "{:x}",
                Sha256::digest(format!("{}\0{}\0{}", self.browser, self.name, target))
            );
            let id = format!("{handle}-{}", &fingerprint[..32]);
            ensure!(
                !tabs.iter().any(|t: &Tab| t.id == id || t.number == number),
                "Ambiguous Browse tab identity"
            );
            tabs.push(Tab {
                id,
                handle,
                number,
                target,
                lent,
                read_only: row["readOnly"] != false && !row["readOnly"].is_null(),
                blocked: !row["handoff"].is_null()
                    || !status["handoff"].is_null()
                    || status["crashed"] == true
                    || status["busy"] == true
                    || row["busy"] == true,
                url: row["url"].as_str().unwrap_or_default().into(),
                title: row["title"].as_str().unwrap_or_default().into(),
            });
        }
        Ok(tabs)
    }
}

fn select_profile<'a>(config: &BrowserControlConfig, status: &'a Value) -> Result<&'a Value> {
    let ext = &status["extension"];
    ensure!(
        ext["connected"] == true && ext["protocolCompatible"] == true,
        "Browse extension disconnected or incompatible ({}). Open the paired Chromium profile and check Browse status",
        ext["pairingState"]
    );
    let browsers = ext["browsers"]
        .as_array()
        .context("Browse does not report profile identities")?;
    let (Some(id), Some(name)) = (&config.browse_id, &config.browse_name) else {
        bail!(
            "Set [browser_control].browse_id and browse_name to the exact paired profile id and name from Browse status. Never use the default implicitly"
        );
    };
    let mut selected = browsers.iter().filter(|b| b["id"] == *id);
    let profile = selected
        .next()
        .context("Selected Browse profile is disconnected")?;
    ensure!(selected.next().is_none(), "Ambiguous Browse profile id");
    ensure!(
        profile["name"] == *name
            && profile["connected"] == true
            && profile["driver"] == "cdp-extension"
            && profile["transport"] == "extension"
            && profile["unresponsive"] != true,
        "Wrong or unavailable Browse Chromium profile. Check the id and name"
    );
    ensure!(
        field(profile, "version")?.starts_with("0.4.")
            && field(&status["relay"], "version")?.starts_with("0.4."),
        "Incompatible Browse relay or extension. Use Browse 0.4.x"
    );
    Ok(profile)
}

struct Tab {
    id: String,
    handle: String,
    number: i64,
    target: String,
    lent: bool,
    read_only: bool,
    blocked: bool,
    url: String,
    title: String,
}

impl Tab {
    fn public(&self) -> Value {
        json!({"id":self.id,"url":self.url,"title":self.title,"lent":self.lent,"readOnly":self.read_only,"blocked":self.blocked})
    }
    fn handle(&self) -> Value {
        if self.lent {
            json!(self.number)
        } else {
            json!(self.handle)
        }
    }
}

impl Adapter {
    pub(super) fn configured(runtime: &Arc<BrowserControlRuntime>) -> Self {
        Self {
            runtime: Arc::downgrade(runtime),
            config: load_machine_config().map(|config| config.browser_control),
            bindings: Mutex::default(),
        }
    }

    fn config(&self) -> Result<&BrowserControlConfig> {
        self.config
            .as_ref()
            .map_err(|_| anyhow::anyhow!("Invalid Browse machine configuration"))
    }

    pub(super) fn browser_id(&self) -> Result<BrowserInstanceId> {
        let id = self
            .config()?
            .browse_id
            .as_deref()
            .context("Configure Browse profile id and name before browser use")?;
        Ok(BrowserInstanceId(format!("browse:{id}")))
    }

    pub(super) fn validate_raw(
        &self,
        request: &CodexNormalizedRequest,
    ) -> Result<BrowserInstanceId> {
        let id = self.browser_id()?;
        if request.method == "getInfo" {
            return Ok(id);
        }
        let params = &request.params;
        ensure!(params["browser_id"] == id.0, "Wrong Browse browser id");
        let command = field(params, "type")?;
        ensure!(
            MATRIX["commands"][command]["tools"].is_array()
                && MATRIX["commands"][command]["support"] != "unavailable",
            "Browse command unavailable"
        );
        let method = match command {
            "create_tab" => "createTab",
            "browser_user_claim_tab" => "claimUserTab",
            "list_tabs" => "getTabs",
            "browser_user_open_tabs" => "getUserTabs",
            _ => "browseCommand",
        };
        ensure!(method == request.method, "Unsupported Browse method");
        match command {
            "create_tab" | "list_tabs" | "browser_user_open_tabs" | "finalize_tabs" => ensure!(
                request.scope == CodexOperationScope::Bridge,
                "Unexpected tab scope"
            ),
            _ => ensure!(
                request.scope == CodexOperationScope::Tab(field(params, "tab_id")?.into()),
                "Wrong Browse tab scope"
            ),
        }
        Ok(id)
    }

    async fn connect(&self) -> Result<Session> {
        tokio::time::timeout(CONNECT_TIMEOUT, Session::connect(self.config()?))
            .await
            .context("Browse status timed out")?
    }

    // The runtime bounds this probe and its control-plane snapshot together.
    pub(super) async fn probe_status(&self) -> BrowserStatusReport {
        let result = match self.config() {
            Ok(config) => Session::connect(config).await,
            Err(error) => Err(error),
        };
        let mut diagnostics = Vec::new();
        let detail = match &result {
            Ok(session) => session.info().to_string(),
            Err(error) => {
                diagnostics.push(runtime_diagnostic("BrowseUnavailable", &error.to_string()));
                error.to_string()
            }
        };
        BrowserStatusReport {
            enabled: true,
            available_targets: vec![BrowserTargetAvailability {
                target: BrowserTargetKind::UserChrome,
                available: result.is_ok(),
                detail,
            }],
            tabs_known: None,
            browser_integration: None,
            control_plane: None,
            diagnostics,
        }
    }

    pub(super) async fn forget(&self, groups: &HashSet<GroupId>) {
        self.bindings
            .lock()
            .await
            .retain(|_, binding| !groups.contains(&binding.group));
    }

    fn runtime(&self) -> Result<Arc<BrowserControlRuntime>> {
        self.runtime.upgrade().context("Browser runtime stopped")
    }

    // Commit at the executor boundary. The original JS connection or MCP
    // waiter can disappear before a dispatched operation finishes.
    async fn bind(&self, group: &GroupId, tab: &Tab) -> Result<()> {
        let runtime = self.runtime()?;
        let mut bindings = self.bindings.lock().await;
        ensure!(
            !bindings.contains_key(&tab.id),
            "Browse tab already claimed"
        );
        let owner = runtime
            .control
            .group(group.clone())
            .await
            .map_err(|_| anyhow::anyhow!("Browse owner expired"))?;
        let key = TabKey::new(self.browser_id()?, tab.id.clone());
        runtime
            .control
            .add_member(group.clone(), owner.lease.principal, key.clone())
            .await
            .map_err(|error| anyhow::anyhow!("Browse ownership refused: {error:?}"))?;
        runtime
            .shared
            .tab_owners
            .lock()
            .await
            .insert(key, group.clone());
        bindings.insert(tab.id.clone(), Binding::new(group, tab));
        Ok(())
    }

    async fn retire(&self, id: &str, group: &GroupId) -> Result<GroupSnapshot> {
        let runtime = self.runtime()?;
        let owner = runtime
            .control
            .group(group.clone())
            .await
            .map_err(|_| anyhow::anyhow!("Browse owner expired"))?;
        let key = TabKey::new(self.browser_id()?, id.to_owned());
        let remaining = runtime
            .control
            .remove_member(group.clone(), owner.lease.principal, key.clone())
            .await
            .map_err(|error| anyhow::anyhow!("Browse ownership cleanup failed: {error:?}"))?;
        let mut owners = runtime.shared.tab_owners.lock().await;
        if owners.get(&key) == Some(group) {
            owners.remove(&key);
        }
        Ok(remaining)
    }

    async fn inventory(&self, session: &mut Session) -> Result<Vec<Tab>> {
        let tabs = session.tabs().await?;
        let mut bindings = self.bindings.lock().await;
        let absent = bindings
            .iter()
            .filter(|(id, binding)| {
                binding.target.is_none()
                    || (binding.created < session.started && session.confirms_absence(id))
            })
            .map(|(id, binding)| (id.clone(), binding.group.clone()))
            .collect::<Vec<_>>();
        for (id, group) in absent {
            // Invalidate immediately and retry cleanup on the next inventory
            // if the scheduler couldn't retire this member yet.
            if let Some(binding) = bindings.get_mut(&id) {
                binding.target = None;
                binding.observation = None;
            }
            self.retire(&id, &group).await?;
            bindings.remove(&id);
        }
        Ok(tabs)
    }

    // Validate the entire journal before resuming. Drop confirmed closures
    // under the binding lock, and never authenticate a replacement target.
    pub(super) async fn resume(
        &self,
        control: &ControlPlane,
        group: &GroupSnapshot,
        principal: &Principal,
    ) -> Result<GroupSnapshot> {
        ensure!(group.lease.principal == *principal, "Wrong Browse owner");
        let mut session = self.connect().await?;
        let tabs = session.tabs().await?;
        let mut restored = Vec::new();
        let mut closed = Vec::new();
        for key in &group.members {
            if session.confirms_absence(&key.tab_id) {
                closed.push(&key.tab_id);
                continue;
            }
            let tab = tabs.iter().find(|t| t.id == key.tab_id && !t.blocked)
                .context("Browse recovery requires the original live target. Check for handoff, a busy tab or a changed profile")?;
            restored.push((tab.id.clone(), Binding::new(&group.group_id, tab)));
        }
        let mut bindings = self.bindings.lock().await;
        ensure!(
            restored.iter().all(|(id, _)| !bindings.contains_key(id)),
            "Browse ownership already restored"
        );
        let mut resumed = control
            .resume_recovered(
                group.group_id.clone(),
                self.browser_id()?,
                principal.clone(),
                group.members.clone(),
                group.membership_revision,
                now_ms(),
            )
            .await
            .map_err(|_| anyhow::anyhow!("Browse recovery refused"))?;
        for id in closed {
            resumed = self.retire(id, &group.group_id).await?;
        }
        bindings.extend(restored);
        Ok(resumed)
    }

    pub(super) async fn execute(
        &self,
        operation: &DispatchOperation,
        payload: IntegrationPayload,
    ) -> ExecutorOutcome {
        let outcome = self.dispatch(operation, payload).await;
        if let Some(runtime) = self.runtime.upgrade() {
            let id = &operation.identity.operation_id;
            match &outcome {
                ExecutorOutcome::DefinitiveSuccess(_) => {
                    commit_operation_reservation(&runtime.shared, id).await
                }
                ExecutorOutcome::DefinitiveFailure(_) => {
                    release_operation_reservation(&runtime.shared, id).await
                }
                ExecutorOutcome::Ambiguous(_) => {}
            }
        }
        outcome
    }

    async fn dispatch(
        &self,
        operation: &DispatchOperation,
        payload: IntegrationPayload,
    ) -> ExecutorOutcome {
        let Some(group) = operation.group_id.as_ref() else {
            return ExecutorOutcome::DefinitiveFailure("Browse needs a caller group".into());
        };
        let mut session = match self.connect().await {
            Ok(s) => s,
            Err(error) => return ExecutorOutcome::DefinitiveFailure(error.to_string()),
        };
        let result = match payload {
            IntegrationPayload::Raw { method, .. } if method == "getInfo" => Ok(session.info()),
            IntegrationPayload::Raw { params, .. } => self.run(&mut session, group, &params).await,
            IntegrationPayload::HighLevel { request, identity } => {
                self.high_level(&mut session, group, request, identity)
                    .await
            }
        };
        match result {
            Ok(value) => ExecutorOutcome::DefinitiveSuccess(value.to_string()),
            Err(error) if session.client.sent_mutation => {
                ExecutorOutcome::Ambiguous(format!("Browse outcome unknown. Do not retry. {error}"))
            }
            Err(error) => ExecutorOutcome::DefinitiveFailure(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests;
