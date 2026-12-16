use super::*;

#[derive(Debug)]
pub(super) struct StaleObservation;

impl std::fmt::Display for StaleObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Stale Browse observation. Observe again")
    }
}

impl std::error::Error for StaleObservation {}

pub(super) struct Observation {
    pub id: String,
    relay: String,
    url: String,
    title: String,
    source: String,
    nodes: Vec<Node>,
}

struct Node {
    role: String,
    text: String,
    reference: String,
    opaque: String,
}

impl Observation {
    pub(super) async fn matches(&self, session: &mut Session, tab: &Tab) -> Result<bool> {
        Ok(self.source == session.observe(tab).await?.source)
    }
    fn parse(source: String, session: &Session, tab: &Tab) -> Self {
        let id = Uuid::new_v4().to_string();
        let nodes = source
            .lines()
            .filter_map(|line| {
                let (label, end) = line.trim().strip_prefix("- ")?.rsplit_once(" [ref=")?;
                let (details, _) = end.split_once(']')?;
                let reference = details.split_whitespace().next()?;
                let digits = reference.strip_prefix('e')?;
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let role = label.split_whitespace().next()?;
                let text = label
                    .split_once(' ')
                    .and_then(|(_, name)| {
                        serde_json::Deserializer::from_str(name)
                            .into_iter::<String>()
                            .next()?
                            .ok()
                    })
                    .unwrap_or_default();
                Some(Node {
                    role: role.to_owned(),
                    text,
                    reference: reference.to_owned(),
                    opaque: format!("{id}-{reference}"),
                })
            })
            .collect();
        Self {
            id,
            relay: session.relay.clone(),
            url: tab.url.clone(),
            title: tab.title.clone(),
            source,
            nodes,
        }
    }

    fn dom(&self) -> Vec<Value> {
        self.nodes.iter().map(|n|json!({"ref":n.opaque,"node_id":n.opaque,"role":n.role,"name":n.text,"text":n.text})).collect()
    }

    pub(super) fn project(&self, params: &Value) -> Value {
        let query = params["element_query"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase();
        let offset = params["element_offset"].as_u64().unwrap_or(0) as usize;
        let limit = params["element_limit"].as_u64().unwrap_or(200) as usize;
        let text_limit = params["text_limit"].as_u64().unwrap_or(4000) as usize;
        let elements: Vec<_> = self
            .dom()
            .into_iter()
            .filter(|n| {
                query.is_empty()
                    || n["name"].to_string().to_lowercase().contains(&query)
                    || n["role"].to_string().to_lowercase().contains(&query)
            })
            .collect();
        let count = elements.len();
        let text = self.text();
        json!({"semanticsComplete":false,"title":self.title,"url":self.url,"text":text.chars().take(text_limit).collect::<String>(),
            "textTruncated":text.chars().count()>text_limit,"elementCount":count,"elementOffset":offset,
            "elements":elements.into_iter().skip(offset).take(limit).collect::<Vec<_>>()})
    }

    fn text(&self) -> String {
        self.source
            .replace("[ref=e", &format!("[ref={}-e", self.id))
    }
}

impl Session {
    pub(super) async fn observe(&mut self, tab: &Tab) -> Result<Observation> {
        let value = self
            .client
            .call("snapshot", json!({"tab":tab.handle()}), false)
            .await?;
        Ok(Observation::parse(
            value
                .as_str()
                .context("Invalid Browse snapshot")?
                .to_owned(),
            self,
            tab,
        ))
    }

    pub(super) async fn screenshot(&mut self, tab: &Tab, options: &Value) -> Result<Value> {
        let mut args = json!({"tab":tab.handle(),"format":"png"});
        if let Some(options) = options.as_object() {
            for (key, value) in options {
                ensure!(
                    matches!(key.as_str(), "fullPage" | "clip"),
                    "Unsupported Browse screenshot option"
                );
                args[key] = value.clone();
            }
        }
        self.client.call("screenshot", args, false).await
    }

    async fn close(&mut self, tab: &Tab) -> Result<()> {
        ensure!(!tab.blocked, "Browse tab busy or handed off");
        let reply = self
            .client
            .call("tabs", json!({"action":"close","tab":tab.handle()}), true)
            .await?;
        let key = if tab.lent { "released" } else { "closed" };
        ensure!(
            reply[key]
                .as_array()
                .is_some_and(|ids| ids.contains(&json!(tab.number))),
            "Browse did not confirm {key}"
        );
        Ok(())
    }
}

fn click_options(command: &str, params: &Value, args: &mut Value) -> Result<()> {
    if let Some(keys) = params.get("keypress").or_else(|| params.get("modifiers")) {
        ensure!(
            keys.as_array()
                .is_some_and(|keys| keys.iter().all(|key| matches!(
                    key.as_str(),
                    Some("Alt" | "Shift" | "Control" | "ControlOrMeta" | "Meta")
                ))),
            "Unsupported Browse click modifiers"
        );
        args["modifiers"] = keys.clone();
    }
    args["clickCount"] = json!(if matches!(
        command,
        "cua_double_click" | "dom_cua_double_click" | "playwright_locator_dblclick"
    ) {
        2
    } else {
        1
    });
    args["button"] = json!(match params.get("button") {
        None => "left",
        Some(v) if *v == "left" || *v == 1 => "left",
        Some(v) if *v == "right" || *v == 3 => "right",
        Some(v) if *v == "middle" || *v == 2 => "middle",
        _ => bail!("Unsupported click button"),
    });
    Ok(())
}

impl Adapter {
    // The creation receipt gives the chosen id and number. Pin the target
    // from status before the list read, which may lose its reply.
    async fn created_tab(
        &self,
        relay: &str,
        receipt: &Value,
        target: &mut Option<String>,
    ) -> Result<(Session, Tab)> {
        let mut fresh = self.connect().await?;
        ensure!(fresh.relay == relay, "Browse restarted during tab creation");
        let mut matching = fresh.targets.iter().filter(|t| t["id"] == receipt["id"]);
        let row = matching.next().context("Created Browse tab missing")?;
        ensure!(
            matching.next().is_none()
                && row["browser"] == receipt["browser"]
                && row["tab"] == receipt["tab"]
                && row["lent"] == false,
            "Created Browse tab changed"
        );
        let current = field(row, "targetId")?;
        ensure!(
            target.get_or_insert_with(|| current.to_owned()) == current,
            "Created Browse target changed"
        );
        let tab = fresh
            .tabs()
            .await?
            .into_iter()
            .find(|t| receipt["id"] == t.handle && receipt["tab"] == t.number && !t.lent)
            .context("Cannot verify created Browse tab")?;
        Ok((fresh, tab))
    }

    async fn open(&self, session: &mut Session, group: &GroupId, params: &Value) -> Result<Value> {
        let id = format!("sky-{}", Uuid::new_v4().simple());
        let url = normalize_browser_open_url(params["url"].as_str().unwrap_or("about:blank"))
            .context("Unsupported Browse URL")?;
        let args = json!({"action":"new","id":id,"browser":session.browser,"url":url});
        let previous_mutation = session.client.sent_mutation;
        let created = session.client.call("tabs", args, true).await?;
        ensure!(
            created["browser"] == session.browser
                && created["id"] == id
                && created["tab"].as_i64().is_some()
                && created["lent"] == false
                && created["existed"] != true,
            "Unexpected Browse tab identity"
        );
        let mut target = None;
        let failure = match self
            .created_tab(&session.relay, &created, &mut target)
            .await
        {
            Ok((_, tab)) => match self.bind(group, &tab).await {
                Ok(()) => return Ok(tab.public()),
                Err(error) => error,
            },
            Err(error) => error,
        };

        // Never repeat new or close. Only compensate an acknowledged
        // creation after independently confirming the same unowned tab.
        let cleanup = async {
            let (mut fresh, tab) = self
                .created_tab(&session.relay, &created, &mut target)
                .await?;
            ensure!(
                !tab.read_only && !self.bindings.lock().await.contains_key(&tab.id),
                "Browse tab is read-only or owned"
            );
            fresh.close(&tab).await
        };
        match tokio::time::timeout(Duration::from_secs(5), cleanup).await {
            Ok(Ok(())) => {
                session.client.sent_mutation = previous_mutation;
                bail!("{failure}. Browse confirmed the new tab was closed")
            }
            _ => bail!(
                "{failure}. Cannot confirm cleanup of Browse tab {id}. Check the paired profile"
            ),
        }
    }

    pub(super) async fn run(
        &self,
        session: &mut Session,
        group: &GroupId,
        params: &Value,
    ) -> Result<Value> {
        let command = field(params, "type")?;
        // The MCP viewport scroll has no pointer. JS scroll requires one,
        // which Browse cannot express. Raw ingress accepts only JS commands.
        let surface = if command == "browser_scroll" {
            "mcp"
        } else {
            "commands"
        };
        ensure!(
            available(&session.client, &MATRIX[surface][command]),
            "Browse command unavailable: {command}"
        );
        if command == "create_tab" {
            return self.open(session, group, params).await;
        }
        let tabs = self.inventory(session).await?;
        let bindings = self.bindings.lock().await;
        let owns = |binding: &Binding, tab: &Tab| {
            binding.group == *group && binding.target.as_ref() == Some(&tab.target)
        };
        let owned = |tab: &Tab| {
            bindings
                .get(&tab.id)
                .is_some_and(|binding| owns(binding, tab))
        };
        match command {
            "browser_user_open_tabs" | "list_tabs" => {
                let visible = tabs.iter().filter(|tab| {
                    if command == "list_tabs" {
                        owned(tab)
                    } else {
                        tab.lent && !tab.blocked && !bindings.contains_key(&tab.id)
                    }
                });
                return Ok(json!(visible.map(Tab::public).collect::<Vec<_>>()));
            }
            "finalize_tabs" => {
                ensure!(
                    params
                        .get("keep")
                        .is_none_or(|keep| keep.as_array().is_some_and(Vec::is_empty)),
                    "Browse finalize supports keep: [] only"
                );
                let closing: Vec<_> = tabs.iter().filter(|t| owned(t)).collect();
                ensure!(
                    closing.iter().all(|t| !t.blocked),
                    "Cannot finalize a busy tab or handoff"
                );
                drop(bindings);
                for tab in closing {
                    session.close(tab).await?;
                    self.bindings.lock().await.remove(&tab.id);
                    self.retire(&tab.id, group).await?;
                }
                return Ok(Value::Null);
            }
            _ => {}
        }
        let id = field(params, "tab_id")?;
        let tab = tabs
            .iter()
            .find(|tab| tab.id == id)
            .context("Browse tab missing or revoked")?;
        ensure!(!tab.blocked, "Browse tab busy or handed off");
        if command == "browser_user_claim_tab" {
            ensure!(
                tab.lent && !bindings.contains_key(id),
                "Only an unclaimed, explicitly lent tab can be claimed"
            );
            drop(bindings);
            self.bind(group, tab).await?;
            return Ok(tab.public());
        }
        ensure!(owned(tab), "Browse tab ownership or target changed");
        drop(bindings);
        match command {
            "playwright_locator_count" => return locator::count(session, tab, params).await,
            "tab_id" => return Ok(json!(id)),
            "close_tab" => {
                session.close(tab).await?;
                self.bindings.lock().await.remove(id);
                self.retire(id, group).await?;
                return Ok(Value::Null);
            }
            "tab_screenshot" => return session.screenshot(tab, &params["options"]).await,
            "dom_cua_get_visible_dom" | "playwright_dom_snapshot" => {
                let observation = session.observe(tab).await?;
                let result = match command {
                    "dom_cua_get_visible_dom" => json!(observation.dom()),
                    _ => json!(observation.text()),
                };
                self.bindings
                    .lock()
                    .await
                    .get_mut(id)
                    .context("Browse tab released")?
                    .observation = Some(observation);
                return Ok(result);
            }
            _ => {}
        }
        ensure!(!tab.read_only, "Read-only Browse tab");
        let mut args = json!({"tab":tab.handle()});
        if matches!(
            command,
            "playwright_locator_click" | "playwright_locator_dblclick"
        ) {
            locator::click_args(params, &mut args)?;
            click_options(command, params, &mut args)?;

            // Consume refs before dispatch, including cancellation or a lost reply.
            // Only a confirmed refusal can preserve the original observation.
            let (created, previous) = {
                let mut bindings = self.bindings.lock().await;
                let binding = bindings
                    .get_mut(id)
                    .filter(|b| owns(b, tab))
                    .context("Browse tab released")?;
                (binding.created, binding.observation.take())
            };
            let result = session.client.call("click", args, true).await;
            if !session.client.sent_mutation
                && let Some(previous) = previous
                && let Some(binding) = self.bindings.lock().await.get_mut(id)
                && binding.created == created
                && owns(binding, tab)
                && binding.observation.is_none()
            {
                binding.observation = Some(previous);
            }
            ensure!(
                result?["clicked"].is_string(),
                "Browse did not confirm locator click"
            );
            return Ok(Value::Null);
        }
        let previous = self
            .bindings
            .lock()
            .await
            .get_mut(id)
            .context("Browse tab released")?
            .observation
            .take();
        if params.get("appshot_id").is_some() || params.get("node_id").is_some() {
            let previous = previous.context(StaleObservation)?;
            ensure!(
                previous.relay == session.relay
                    && previous.url == tab.url
                    && params.get("appshot_id").is_none_or(|id| *id == previous.id),
                StaleObservation
            );
            if let Some(reference) = params.get("node_id") {
                let node = previous
                    .nodes
                    .iter()
                    .find(|n| *reference == n.opaque)
                    .context(StaleObservation)?;
                args["ref"] = json!(node.reference);
            }
            ensure!(
                session.observe(tab).await?.source == previous.source,
                StaleObservation
            );
        }
        let tool = match command {
            "navigate_tab_url" => {
                args["url"] = json!(
                    normalize_browser_open_url(field(params, "url")?)
                        .context("Unsupported Browse URL")?
                );
                "navigate"
            }
            "cua_click" | "cua_double_click" | "dom_cua_click" | "dom_cua_double_click" => {
                if command.starts_with("cua_") {
                    for key in ["x", "y"] {
                        args[key] = json!(
                            params[key]
                                .as_f64()
                                .filter(|v| *v >= 0.)
                                .context("Invalid click point")?
                        );
                    }
                } else {
                    ensure!(args["ref"].is_string(), "Browse click needs a ref");
                }
                click_options(command, params, &mut args)?;
                "click"
            }
            "dom_cua_type" | "cua_type" => {
                args["text"] = json!(field(params, "text")?);
                "type"
            }
            "dom_cua_keypress" | "cua_keypress" => {
                let keys = params["keys"]
                    .as_array()
                    .context("Missing keys")?
                    .iter()
                    .map(|v| v.as_str().context("Invalid key"))
                    .collect::<Result<Vec<_>>>()?;
                ensure!(!keys.is_empty(), "Missing keys");
                args["key"] = json!(keys.join("+"));
                "press"
            }
            "browser_scroll" => {
                ensure!(
                    params["x"].is_null() && params["y"].is_null(),
                    "Browse supports viewport scrolling only"
                );
                for (key, source) in [("deltaX", "scrollX"), ("deltaY", "scrollY")] {
                    if let Some(value) = params.get(source).filter(|v| v.is_number()) {
                        args[key] = value.clone();
                    }
                }
                ensure!(
                    args["deltaX"].is_number() || args["deltaY"].is_number(),
                    "Missing scroll delta"
                );
                "scroll"
            }
            "tab_browser_auth_handoff" => {
                args["message"] = json!(field(params, "message")?);
                args["timeoutSeconds"] = json!(12);
                "handoff"
            }
            _ => bail!("Unsupported Browse command"),
        };
        let result = session.client.call(tool, args, true).await?;
        if tool == "handoff" {
            ensure!(
                result["outcome"] == "continued",
                "Browse handoff did not continue"
            );
            return Ok(json!({"outcome":"continued"}));
        }
        Ok(Value::Null)
    }
}
