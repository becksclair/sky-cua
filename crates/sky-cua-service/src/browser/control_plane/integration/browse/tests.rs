use super::*;
use crate::browser::protocol::{read_frame, write_frame};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};
use tokio::net::UnixStream;

struct Fixture {
    root: PathBuf,
    runtime: Arc<BrowserControlRuntime>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.runtime.control.flush_persistence();
        fs::remove_dir_all(&self.root).unwrap();
    }
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("browse-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let binary = root.join("browse");
        fs::write(&binary, include_str!("fixture.py")).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let runtime = BrowserControlRuntime::new_with_recovery_path(root.join("recovery.json"));
        let config = root.join("sky.toml");
        fs::write(&config, format!("[browser_control]\nbrowse_binary = {binary:?}\nbrowse_id = 'test'\nbrowse_name = 'Fixture'\n")).unwrap();
        // nextest gives each fixture its own process.
        unsafe { std::env::set_var("SKY_CUA_CONFIG_PATH", config) };
        let adapter = Adapter::configured(&runtime);
        assert!(runtime.shared.browse.set(adapter).is_ok());
        let fixture = Self { root, runtime };
        fixture.save(json!({"tabs":[], "relay":"initial"}));
        fixture
    }

    fn restart(&mut self) {
        self.runtime.control.flush_persistence();
        let restarted =
            BrowserControlRuntime::new_with_recovery_path(self.root.join("recovery.json"));
        assert!(
            restarted
                .shared
                .browse
                .set(Adapter::configured(&restarted))
                .is_ok()
        );
        self.runtime = restarted;
    }

    fn state(&self) -> Value {
        serde_json::from_slice(&fs::read(self.root.join("state")).unwrap()).unwrap()
    }
    fn save(&self, v: Value) {
        fs::write(self.root.join("state"), v.to_string()).unwrap();
    }
    fn calls(&self, tool: &str) -> usize {
        fs::read_to_string(self.root.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|line| *line == tool)
            .count()
    }
    fn connect(&self, session: &str) -> Caller {
        let (client, server) = UnixStream::pair().unwrap();
        tokio::spawn(crate::codex_browser_compat::serve_connection(
            server,
            self.runtime.clone(),
        ));
        Caller {
            client,
            session: session.into(),
            seq: 0,
        }
    }
}
struct Caller {
    client: UnixStream,
    session: String,
    seq: u64,
}
impl Caller {
    async fn send(&mut self, method: &str, mut params: Value) {
        self.seq += 1;
        params["session_id"] = json!(self.session);
        params["turn_id"] = json!("turn");
        params["browser_id"] = json!("browse:test");
        write_frame(
            &mut self.client,
            &json!({"jsonrpc":"2.0","id":self.seq,"method":method,"params":params}),
        )
        .await
        .unwrap();
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.send(method, params).await;
        read_frame(&mut self.client).await.unwrap().unwrap()
    }
    async fn open(&mut self) -> Value {
        let result = self.call("createTab", json!({"type":"create_tab"})).await;
        assert!(result["result"]["id"].is_string(), "{result}");
        result["result"]["id"].clone()
    }
    async fn observe(&mut self, id: &Value) -> Value {
        let result = self
            .call(
                "browseCommand",
                json!({"type":"dom_cua_get_visible_dom","tab_id":id}),
            )
            .await;
        assert_eq!(result["result"][0]["text"], "Increment", "{result}");
        result["result"][0]["node_id"].clone()
    }
}

#[tokio::test]
async fn browse_discovery_and_profile_must_match_before_dispatch() {
    let fixture = Fixture::new();
    let mut a = fixture.connect("a");
    let mut state = fixture.state();
    state["disabled"] = json!("click");
    fixture.save(state.clone());
    let info = a.call("getInfo", json!({})).await;
    assert_eq!(info["result"]["id"], "browse:test", "{info}");
    assert!(
        !info["result"]["commands"]
            .as_array()
            .unwrap()
            .contains(&json!("cua_click"))
    );
    let unsupported = a
        .call(
            "browseCommand",
            json!({"type":"playwright_evaluate","tab_id":"foreign"}),
        )
        .await;
    assert!(unsupported["error"].is_object(), "{unsupported}");
    assert_eq!(fixture.calls("status"), 1);
    state["profile"] = json!("Other");
    fixture.save(state);
    let refused = a.call("createTab", json!({"type":"create_tab"})).await;
    assert!(refused.to_string().contains("profile"), "{refused}");
    assert_eq!(fixture.calls("tabs"), 0);
}

#[tokio::test]
async fn browse_refs_expire_on_navigation_reconnect_and_target_change() {
    let fixture = Fixture::new();
    let mut a = fixture.connect("a");
    let mut b = fixture.connect("b");
    let id = a.open().await;
    assert_eq!(
        b.call("getTabs", json!({"type":"list_tabs"})).await["result"],
        json!([])
    );
    let foreign = b
        .call("browseCommand", json!({"type":"close_tab","tab_id":id}))
        .await;
    assert!(foreign["error"].is_object(), "{foreign}");
    for key in ["body", "relay", "url", "targetId"] {
        let node = a.observe(&id).await;
        let mut state = fixture.state();
        if matches!(key, "url" | "targetId") {
            state["tabs"][0][key] = json!("changed");
        } else {
            state[key] = json!("changed");
        }
        fixture.save(state);
        let refused = a
            .call(
                "browseCommand",
                json!({"type":"dom_cua_click","tab_id":id,"node_id":node}),
            )
            .await;
        assert!(refused["error"].is_object(), "{key}: {refused}");
    }
    assert_eq!(fixture.calls("click"), 0);
}

#[tokio::test]
async fn browse_lending_handoff_and_revocation_never_close_a_user_tab() {
    let fixture = Fixture::new();
    let mut a = fixture.connect("a");
    let mut state = fixture.state();
    state["tabs"] = json!([{"browser":"test","tab":3,"lent":true,"targetId":"USER","readOnly":true},{"browser":"test","tab":5,"lent":false,"targetId":"UNRELATED"}]);
    fixture.save(state.clone());
    let listed = a
        .call("getUserTabs", json!({"type":"browser_user_open_tabs"}))
        .await;
    let id = &listed["result"][0]["id"];
    assert_eq!(listed["result"].as_array().unwrap().len(), 1);
    let claimed = a
        .call(
            "claimUserTab",
            json!({"type":"browser_user_claim_tab","tab_id":id}),
        )
        .await;
    assert_eq!(claimed["result"]["id"], *id, "{claimed}");
    a.observe(id).await;
    let denied = a
        .call(
            "browseCommand",
            json!({"type":"cua_click","tab_id":id,"x":1,"y":1}),
        )
        .await;
    assert!(denied["error"].is_object());
    state["tabs"][0]["handoff"] = json!({"message":"Wait"});
    fixture.save(state.clone());
    let close = json!({"type":"close_tab","tab_id":id});
    assert!(a.call("browseCommand", close.clone()).await["error"].is_object());
    state["tabs"][0]["handoff"] = Value::Null;
    fixture.save(state);
    assert!(a.call("browseCommand", close.clone()).await["error"].is_null());
    assert_eq!(fixture.state()["tabs"][0]["targetId"], "UNRELATED");
    assert!(a.call("browseCommand", close).await["error"].is_object());
    assert_eq!(fixture.calls("click"), 0);
}

#[tokio::test]
async fn browse_site_refusal_never_falls_back_or_retries() {
    let fixture = Fixture::new();
    let mut a = fixture.connect("a");
    let id = a.open().await;
    let mut state = fixture.state();
    state["site_denied"] = json!(true);
    fixture.save(state);
    let response = a
        .call(
            "browseCommand",
            json!({
                "type":"navigate_tab_url", "tab_id":id, "url":"https://restricted.invalid/"
            }),
        )
        .await;
    assert!(
        response.to_string().contains("site restrictions"),
        "{response}"
    );
    assert_eq!(fixture.calls("navigate"), 1);
    assert_eq!(fixture.calls("eval"), 0);
    a.observe(&id).await;
}

#[tokio::test]
async fn browse_lost_reply_is_ambiguous_and_never_replayed() {
    let fixture = Fixture::new();
    let mut a = fixture.connect("a");
    let id = a.open().await;
    let node = a.observe(&id).await;
    let mut state = fixture.state();
    state["disconnect"] = json!(true);
    fixture.save(state);
    let failed = a
        .call(
            "browseCommand",
            json!({"type":"dom_cua_click","tab_id":id,"node_id":node}),
        )
        .await;
    assert!(failed.to_string().contains("unknown"), "{failed}");
    assert_eq!(fixture.calls("click"), 1);
}

fn context(session: &str) -> BrowserRequestContext {
    let operation = Uuid::new_v4().to_string();
    BrowserRequestContext {
        provenance: BrowserCallerProvenance {
            caller: BrowserCallerKind::OpenCode,
            source: BrowserProvenanceSource::RequestMetadataDeclaration,
            connection_id: session.to_owned(),
            declared_caller: Some("opencode".into()),
            client_info: None,
        },
        logical_identity: BrowserLogicalIdentity {
            session_id: session.to_owned(),
            thread_id: None,
            turn_id: None,
        },
        operation_identity: BrowserOperationIdentity {
            operation_id: operation.clone(),
            request_id_fingerprint: operation,
        },
    }
}

#[tokio::test]
async fn browse_mcp_resolves_and_revalidates_refs_before_click_and_type() {
    let fixture = Fixture::new();
    fixture.save(json!({
        "tabs": [], "relay": "initial", "trace_inputs": true,
        "body": "- textbox \"Decoy\" [ref=e2]\n- textbox \"Message\" [ref=e17]"
    }));
    let send = |request| fixture.runtime.high_level(request, context("owner"));
    let BrowserResponse::Open { response } = send(BrowserRequest::Open {
        target: None,
        url: None,
    })
    .await
    .unwrap() else {
        panic!("expected open")
    };
    let tab_id = response.tab.unwrap().tab_id;
    let handle = fixture.state()["tabs"][0]["id"].clone();
    let mut shot = response.destination_appshot.unwrap();
    for (name, tool) in [("Increment", "click"), ("Message", "type")] {
        let AppShotCapture::Browser {
            semantic_snapshot, ..
        } = &shot.capture
        else {
            panic!("expected browser AppShot")
        };
        let element = semantic_snapshot["elements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|element| element["name"] == name)
            .unwrap();
        let element_ref = field(element, "ref").unwrap().to_owned();
        let appshot_id = Some(shot.appshot_id);
        let request = if tool == "click" {
            BrowserRequest::ClickElement {
                target: None,
                tab_id: tab_id.clone(),
                element_ref,
                appshot_id,
            }
        } else {
            BrowserRequest::TypeTextElement {
                target: None,
                tab_id: tab_id.clone(),
                element_ref,
                appshot_id,
                text: " Q ".into(),
            }
        };
        let response = send(request.clone()).await.unwrap();
        assert!(matches!(
            (tool, response),
            ("click", BrowserResponse::Click { .. }) | ("type", BrowserResponse::TypeText { .. })
        ));
        let BrowserResponse::AppShotRequired { rejection } = send(request).await.unwrap() else {
            panic!("replaying a consumed ref must not dispatch")
        };
        assert_eq!(rejection.reason, AppShotRejectionReason::Stale);
        shot = rejection.fresh_appshot;
    }

    // Browse focuses the target inside type(ref, text). A separate click or
    // a bare type would risk sending the text to the previously focused field.
    let trace = fs::read_to_string(fixture.root.join("inputs")).unwrap();
    let calls: Vec<Value> = trace
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let snapshot = json!(["snapshot", {"tab":handle}]);
    assert_eq!(
        calls,
        [
            json!([snapshot, "click", {"tab":handle, "ref":"e1", "button":"left", "clickCount":1}]),
            json!([snapshot, "type", {"tab":handle, "ref":"e17", "text":" Q "}]),
        ]
    );
}

#[tokio::test]
async fn browse_mcp_appshot_cancellation_and_stale_ref() {
    let fixture = Fixture::new();
    let runtime = &fixture.runtime;
    let response = runtime
        .high_level(
            BrowserRequest::Open {
                target: None,
                url: None,
            },
            context("a"),
        )
        .await
        .unwrap();
    let BrowserResponse::Open { response } = response else {
        panic!()
    };
    let id = response.tab.unwrap().tab_id;
    let shot = response
        .destination_appshot
        .expect("Open must provide a destination AppShot when supported");
    assert!(!shot.coverage.semantics_complete);
    assert_eq!(shot.coverage.total_semantic_nodes, None);
    let click = |appshot_id| BrowserRequest::Click {
        target: None,
        tab_id: id.clone(),
        x: 0.,
        y: 0.,
        appshot_id: Some(appshot_id),
    };
    assert!(
        runtime
            .high_level(click(shot.appshot_id.clone()), context("b"))
            .await
            .is_err()
    );
    let mut limited = fixture.state();
    limited["disabled"] = json!("screenshot");
    fixture.save(limited.clone());
    assert!(
        runtime
            .high_level(click(shot.appshot_id), context("a"))
            .await
            .is_err()
    );
    assert_eq!(fixture.calls("click"), 0);
    limited["disabled"] = Value::Null;
    fixture.save(limited);
    let stale = runtime
        .high_level(click("invalid".into()), context("a"))
        .await
        .unwrap();
    let BrowserResponse::AppShotRequired { rejection } = stale else {
        panic!()
    };
    assert_eq!(fixture.calls("click"), 0);
    let mut state = fixture.state();
    state["pause"] = json!(true);
    fixture.save(state);
    let ctx = context("a");
    let operation = ctx.operation_identity.operation_id.clone();
    let request = click(rejection.fresh_appshot.appshot_id);
    let task = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.high_level(request, ctx).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture.calls("click") == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(runtime.cancel_mcp_operation("b", &operation).await.is_err());
    runtime.cancel_mcp_operation("a", &operation).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(fixture.calls("click"), 1);
}

#[tokio::test]
async fn browse_restart_resumes_exact_membership_and_discards_old_refs() {
    let mut fixture = Fixture::new();
    let mut a = fixture.connect("original");
    let id = a.open().await;
    let node = a.observe(&id).await;
    a.open().await;
    let mut state = fixture.state();
    state["tabs"].as_array_mut().unwrap().pop();
    fixture.save(state);
    fixture.restart();
    let mut a = fixture.connect("original");
    let original = fixture.state();
    let mut changed = original.clone();
    changed["tabs"][0]["targetId"] = json!("replacement");
    fixture.save(changed);
    let refused = a.call("getTabs", json!({"type":"list_tabs"})).await;
    assert!(
        refused["error"]
            .to_string()
            .contains("original live target"),
        "{refused}"
    );
    fixture.save(original);
    let listed = a.call("getTabs", json!({"type":"list_tabs"})).await;
    assert_eq!(listed["result"][0]["id"], id, "{listed}");
    let failed = a
        .call(
            "browseCommand",
            json!({"type":"dom_cua_click","tab_id":id,"node_id":node}),
        )
        .await;
    assert!(failed["error"].is_object(), "{failed}");
    assert_eq!(fixture.calls("click"), 0);
    assert_ne!(a.observe(&id).await, node);
    let finalized = a
        .call("browseCommand", json!({"type":"finalize_tabs","keep":[]}))
        .await;
    assert!(finalized["error"].is_null(), "{finalized}");
    assert_eq!(fixture.state()["tabs"], json!([]));
    assert!(
        fixture
            .runtime
            .control
            .groups()
            .await
            .iter()
            .all(|g| g.members.is_empty())
    );
}

impl Fixture {
    async fn lend(&self, caller: &mut Caller) -> Value {
        let mut state = self.state();
        state["tabs"] = json!([{"browser":"test","tab":3,"lent":true,"targetId":"USER"}]);
        self.save(state);
        let listed = caller
            .call("getUserTabs", json!({"type":"browser_user_open_tabs"}))
            .await;
        let id = listed["result"][0]["id"].clone();
        assert!(id.is_string(), "{listed}");
        let claimed = caller
            .call(
                "claimUserTab",
                json!({"type":"browser_user_claim_tab","tab_id":id}),
            )
            .await;
        assert_eq!(claimed["result"]["id"], id, "{claimed}");
        id
    }

    async fn wait_held(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !self.root.join("held").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn browse_timeout_allows_the_user_tab_to_be_returned() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let id = f.lend(&mut a).await;
    let mut state = f.state();
    state["timeout"] = json!(true);
    f.save(state);
    let response = a
        .call(
            "browseCommand",
            json!({"type":"tab_browser_auth_handoff","tab_id":id,"message":"Continue"}),
        )
        .await;
    assert!(
        response["error"].to_string().contains("timeout"),
        "{response}"
    );
    let list = a.call("getTabs", json!({"type":"list_tabs"})).await;
    assert_eq!(list["result"][0]["id"], id, "{list}");
    let close = a
        .call("browseCommand", json!({"type":"close_tab","tab_id":id}))
        .await;
    assert!(close["error"].is_null(), "{close}");
    assert_eq!(f.calls("handoff"), 1);
    assert_eq!(f.state()["tabs"], json!([]));
}

#[tokio::test]
async fn browse_relending_after_revocation_requires_a_new_claim() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let id = f.lend(&mut a).await;
    a.observe(&id).await;
    let mut state = f.state();
    state["tabs"] = json!([]);
    f.save(state);
    let list = a.call("getTabs", json!({"type":"list_tabs"})).await;
    assert_eq!(list["result"], json!([]));
    let mut b = f.connect("b");
    let next = f.lend(&mut b).await;
    let refused = a
        .call(
            "browseCommand",
            json!({"type":"cua_click","tab_id":id,"x":1,"y":1}),
        )
        .await;
    assert!(refused["error"].is_object());
    assert_eq!(f.calls("click"), 0);
    b.observe(&next).await;
}

#[tokio::test]
async fn browse_expiry_releases_lent_tab() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let id = f.lend(&mut a).await;
    a.observe(&id).await;
    let group = f.runtime.control.groups().await.pop().unwrap();
    f.runtime
        .control
        .disconnect(group.lease.principal, now_ms())
        .await;
    f.runtime.control.tick(now_ms() + 601_000).await;
    f.runtime.prune_released_groups().await;
    assert!(f.runtime.control.groups().await.is_empty());
    let mut b = f.connect("b");
    f.lend(&mut b).await;
}

#[tokio::test]
async fn browse_locators_resolve_live_without_snapshots_or_preflight_counts() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let id = a.open().await;
    let locator = json!({"kind":"getByRole","args":["button",{"name":"Increment","exact":true}],
        "parent":{"kind":"locator","args":["#scope",{}]}});
    let count = json!({"type":"playwright_locator_count","tab_id":id,"locator":locator});
    let click = json!({"type":"playwright_locator_click","tab_id":id,"locator":locator});
    let mut state = f.state();
    state["selector"] = json!(r##"css=#scope >> internal:role=button[name="Increment"s]"##);
    for matches in [0, 1, 2001] {
        state["matches"] = json!(matches);
        f.save(state.clone());
        let reply = a.call("browseCommand", count.clone()).await;
        assert_eq!(reply["result"], matches, "{reply}");
        let reply = a.call("browseCommand", click.clone()).await;
        if matches == 1 {
            assert!(reply["error"].is_null(), "{reply}");
        } else {
            let error = reply["error"].to_string();
            assert!(
                error.contains(if matches == 0 {
                    "zero matches"
                } else {
                    "multiple matches"
                }),
                "{reply}"
            );
            assert!(!error.contains("PRIVATE") && !error.contains("outcome unknown"));
        }
    }
    assert_eq!(f.calls("execute"), 3);
    assert_eq!(f.calls("click"), 3);
    assert_eq!(f.calls("snapshot"), 0);

    for invalid in ["tab: 2\n\n1", "tab: 1\n\n-1", "tab: 1\n\nunknown\n\n1"] {
        state["count_reply"] = json!(invalid);
        f.save(state.clone());
        let reply = a.call("browseCommand", count.clone()).await;
        assert!(reply["error"].is_object(), "{reply}");
    }
}

#[tokio::test]
async fn browse_locator_click_only_consumes_refs_after_possible_input() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let id = a.open().await;
    let click = json!({"type":"playwright_locator_click","tab_id":id,
        "locator":{"kind":"locator","args":["button"]}});
    let mut state = f.state();
    state["selector"] = json!("css=button");
    let mut invalid = click.clone();
    invalid["button"] = json!("unsupported");
    let node = a.observe(&id).await;
    assert!(a.call("browseCommand", invalid).await["error"].is_object());
    for matches in [0, 2] {
        state["matches"] = json!(matches);
        f.save(state.clone());
        assert!(a.call("browseCommand", click.clone()).await["error"].is_object());
    }
    let by_ref = |node: Value| json!({"type":"dom_cua_click","tab_id":id,"node_id":node});
    let reply = a.call("browseCommand", by_ref(node)).await;
    assert!(reply["error"].is_null(), "{reply}");

    for disconnect in [false, true] {
        let node = a.observe(&id).await;
        state["matches"] = json!(1);
        state["disconnect"] = json!(disconnect);
        f.save(state.clone());
        let reply = a.call("browseCommand", click.clone()).await;
        assert_eq!(reply["error"].is_object(), disconnect, "{reply}");
        if disconnect {
            assert!(reply.to_string().contains("unknown"), "{reply}");
        }
        let reply = a.call("browseCommand", by_ref(node)).await;
        assert!(reply["error"].is_object(), "{reply}");
    }
    assert_eq!(f.calls("click"), 5);
}

#[tokio::test]
async fn browse_locator_discovery_requires_live_inputs_and_never_advertises_scripts() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let id = a.open().await;
    for (missing, count, click) in [
        ("code", false, true),
        ("selector", true, false),
        ("tab", false, false),
        ("", true, true),
    ] {
        let mut state = f.state();
        state["missing"] = json!(missing);
        f.save(state);
        let info = a.call("getInfo", json!({})).await;
        let commands = info["result"]["commands"].as_array().unwrap();
        assert_eq!(commands.contains(&json!("playwright_locator_count")), count);
        assert_eq!(commands.contains(&json!("playwright_locator_click")), click);
        assert!(commands.contains(&json!("cua_click")));
        for (command, enabled) in [
            ("playwright_locator_count", count),
            ("playwright_locator_click", click),
        ] {
            if !enabled {
                let request = json!({"type":command, "tab_id":id, "locator":{"kind":"locator","args":["button"]}});
                assert!(a.call("browseCommand", request).await["error"].is_object());
            }
        }
        for command in ["execute", "eval", "playwright_evaluate", "tab_cdp_call"] {
            assert!(!commands.contains(&json!(command)));
            let reply = a
                .call("browseCommand", json!({"type":command,"tab_id":id}))
                .await;
            assert!(reply["error"].is_object(), "{reply}");
        }
    }
    assert_eq!(f.calls("execute"), 0);
    assert_eq!(f.calls("click"), 0);
}

#[tokio::test]
async fn browse_locator_dispatch_refuses_unsupported_queries_and_wrong_owners() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let mut b = f.connect("b");
    let id = a.open().await;
    let click = json!({"type":"playwright_locator_click","tab_id":id,"locator":{"kind":"getByText","args":["Save"]}});
    let mut count = click.clone();
    count["type"] = json!("playwright_locator_count");
    for invalid in [
        json!({"kind":"first","args":[]}),
        json!({"kind":"locator","args":["button >> nth=0"]}),
        json!({"kind":"getByText","args":[{}]}),
        json!({"kind":"getByRole","args":["button",{"name":{} }]}),
        json!({"kind":"getByRole","args":["button",{"unknown":true}]}),
        json!({"kind":"getByText","args":["Save"],"parent":{"kind":"filter","args":[{}]}}),
    ] {
        let mut request = click.clone();
        request["locator"] = invalid;
        let reply = a.call("browseCommand", request).await;
        assert!(reply["error"].is_object(), "{reply}");
    }
    for mut request in [click.clone(), count.clone()] {
        assert!(b.call("browseCommand", request.clone()).await["error"].is_object());
        request["code"] = json!("ignored");
        assert!(a.call("browseCommand", request).await["error"].is_object());
    }
    let initial = f.state();
    for key in ["busy", "handoff", "readOnly", "targetId"] {
        let mut state = initial.clone();
        state["tabs"][0][key] = if key == "targetId" {
            json!("replacement")
        } else {
            json!(true)
        };
        f.save(state);
        assert!(a.call("browseCommand", click.clone()).await["error"].is_object());
        if key != "readOnly" {
            assert!(a.call("browseCommand", count.clone()).await["error"].is_object());
        }
    }
    assert_eq!(f.calls("click"), 0);
    assert_eq!(f.calls("execute"), 0);
}

#[tokio::test]
async fn browse_detached_open_commits_membership() {
    let f = Fixture::new();
    let mut state = f.state();
    state["hold"] = json!("screenshot");
    f.save(state);
    let ctx = context("a");
    let operation = ctx.operation_identity.operation_id.clone();
    let runtime = f.runtime.clone();
    let task = tokio::spawn(async move {
        runtime
            .high_level(
                BrowserRequest::Open {
                    target: None,
                    url: None,
                },
                ctx,
            )
            .await
    });
    f.wait_held().await;
    f.runtime
        .cancel_mcp_operation("a", &operation)
        .await
        .unwrap();
    assert!(task.await.unwrap().is_err());
    fs::write(f.root.join("released"), "").unwrap();
    let list = f
        .runtime
        .high_level(BrowserRequest::ListTabs { target: None }, context("a"))
        .await
        .unwrap();
    let BrowserResponse::ListTabs { response } = list else {
        panic!()
    };
    let tab_id = response.tabs[0].tab_id.clone();
    f.runtime
        .high_level(
            BrowserRequest::Screenshot {
                target: None,
                tab_id,
                include_image_data: true,
            },
            context("a"),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn browse_disconnected_js_open_is_owned_on_reconnect() {
    let f = Fixture::new();
    let mut state = f.state();
    state["hold"] = json!("tabs");
    f.save(state);
    let mut a = f.connect("a");
    a.send("createTab", json!({"type":"create_tab"})).await;
    f.wait_held().await;
    drop(a);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !f.runtime.shared.connections.lock().await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    fs::write(f.root.join("released"), "").unwrap();
    let mut a = f.connect("a");
    let list = a.call("getTabs", json!({"type":"list_tabs"})).await;
    let id = &list["result"][0]["id"];
    assert!(id.is_string(), "{list}");
    a.observe(id).await;
}

#[tokio::test]
async fn browse_revocation_retires_ownership_without_settling_a_lost_click() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let id = f.lend(&mut a).await;
    let mut state = f.state();
    state["disconnect"] = json!(true);
    f.save(state.clone());
    let lost = a
        .call(
            "browseCommand",
            json!({"type":"cua_click","tab_id":id,"x":1,"y":1}),
        )
        .await;
    assert!(lost.to_string().contains("unknown"), "{lost}");
    state["tabs"] = json!([]);
    f.save(state);
    let mut b = f.connect("b");
    let absent = b
        .call("getUserTabs", json!({"type":"browser_user_open_tabs"}))
        .await;
    assert_eq!(absent["result"], json!([]), "{absent}");
    let next = f.lend(&mut b).await;
    b.observe(&next).await;
    let still_pending = a.call("getTabs", json!({"type":"list_tabs"})).await;
    assert!(
        still_pending.to_string().contains("SettlementRequired"),
        "{still_pending}"
    );
    assert_eq!(f.calls("click"), 1);
}

#[tokio::test]
async fn browse_restart_drops_a_returned_loan_when_an_agent_tab_reuses_its_number() {
    let mut f = Fixture::new();
    let mut a = f.connect("a");
    let loan = f.lend(&mut a).await;
    let kept = a.open().await;
    let mut state = f.state();
    state["tabs"][0] =
        json!({"browser":"test","tab":3,"lent":false,"id":"lent-3","targetId":"OTHER"});
    f.save(state);
    drop(a);
    f.restart();

    let mut a = f.connect("a");
    let listed = a.call("getTabs", json!({"type":"list_tabs"})).await;
    assert_eq!(listed["result"][0]["id"], kept, "{listed}");
    assert_eq!(listed["result"].as_array().unwrap().len(), 1);
    let stale = a
        .call("browseCommand", json!({"type":"close_tab","tab_id":loan}))
        .await;
    assert!(stale["error"].is_object(), "{stale}");
    assert_eq!(f.calls("tabs.close"), 0);
    a.observe(&kept).await;
}

#[tokio::test]
async fn browse_failed_open_verification_closes_only_the_confirmed_new_tab() {
    for mode in ["lose_status_after_new", "lose_list"] {
        let f = Fixture::new();
        let mut a = f.connect("a");
        let kept = a.open().await;
        let mut state = f.state();
        let before = state["tabs"].clone();
        state[mode] = json!(true);
        f.save(state);
        let result = a.call("createTab", json!({"type":"create_tab"})).await;
        assert!(
            result["error"]
                .to_string()
                .contains("confirmed the new tab was closed"),
            "{result}"
        );
        assert_eq!(f.state()["tabs"], before);
        assert_eq!(f.calls("tabs.new"), 2);
        assert_eq!(f.calls("tabs.close"), 1);
        a.observe(&kept).await;
    }
}

#[tokio::test]
async fn browse_failed_bind_closes_the_unowned_new_tab() {
    let f = Fixture::new();
    let adapter = f.runtime.shared.browse.get().unwrap();
    let mut session = adapter.connect().await.unwrap();
    let error = adapter
        .run(
            &mut session,
            &GroupId("expired".into()),
            &json!({"type":"create_tab"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("owner expired"), "{error}");
    assert_eq!(f.state()["tabs"], json!([]));
    assert_eq!(f.calls("tabs.new"), 1);
    assert_eq!(f.calls("tabs.close"), 1);
}

#[tokio::test]
async fn browse_open_cleanup_never_closes_a_replacement_or_a_handoff() {
    for replacement in [
        json!({"lent": true}),
        json!({"busy": true}),
        json!({"readOnly": true}),
        json!({"handoff":{"message":"Wait"}}),
        json!({"targetId":"OTHER"}),
        json!({"tab":10}),
        json!({"browser":"other"}),
    ] {
        let f = Fixture::new();
        let mut a = f.connect("a");
        let mut state = f.state();
        state["lose_list"] = json!(true);
        state["replacement"] = replacement;
        f.save(state);
        let result = a.call("createTab", json!({"type":"create_tab"})).await;
        assert!(result.to_string().contains("unknown"), "{result}");
        assert_eq!(f.calls("tabs.new"), 1);
        assert_eq!(f.calls("tabs.close"), 0);
    }
}

#[tokio::test]
async fn browse_unknown_create_or_cleanup_is_not_replayed() {
    for (mode, closes) in [("lose_new", 0), ("restart", 0), ("lose_close", 1)] {
        let f = Fixture::new();
        let mut a = f.connect("a");
        let mut state = f.state();
        state["lose_list"] = json!(true);
        state[mode] = json!(true);
        f.save(state);
        let result = a.call("createTab", json!({"type":"create_tab"})).await;
        assert!(result.to_string().contains("unknown"), "{result}");
        assert_eq!(f.calls("tabs.new"), 1);
        assert_eq!(f.calls("tabs.close"), closes);
    }
}

mod profiles;
