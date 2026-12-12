use super::*;

fn settings(f: &Fixture, keys: &str) {
    let binary = f.root.join("browse");
    fs::write(
        f.root.join("sky.toml"),
        format!("[browser_control]\nbrowse_binary = {binary:?}\n{keys}"),
    )
    .unwrap();
}

#[tokio::test]
async fn browse_default_stays_bound_across_order_restart_disconnect_and_override() {
    let mut f = Fixture::new();
    settings(&f, "");
    f.restart();
    let mut state = f.state();
    let personal = json!({"id":"test","default":false});
    let work = json!({"id":"team","default":true,"version":"0.3.1"});
    state["links"] = json!([work, personal]);
    state["compatible"] = json!(false);
    f.save(state.clone());
    let mut a = f.connect("a");
    let refused = a.call("getInfo", json!({})).await;
    assert!(refused.to_string().contains("setup-browse"), "{refused}");
    assert_eq!(f.calls("status"), 0);

    // A verified setup pins exactly the selected pairing. No caller ever
    // sees the UUID, even when two paired profiles have the same name.
    let binary = f.root.join("browse");
    let mut client = Client::connect(binary.to_str().unwrap()).await.unwrap();
    let status = client.call("status", json!({}), false).await.unwrap();
    let (_, pin) = profile::identify(binary.to_str().unwrap(), &status, "test", None)
        .await
        .unwrap();
    let path = profile::binding_path(None).unwrap();
    pin.save(&path).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("943e354e"));
    let other = profile::Pin {
        id: "team".into(),
        fingerprint: "a".repeat(64),
    };
    assert!(other.save(&path).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    f.restart();
    let mut a = f.connect("a");
    let info = a.call("getInfo", json!({})).await;
    assert_eq!(info["result"]["id"], "browse:test", "{info}");
    assert!(!info.to_string().contains("943e354e"));
    let tab = a.open().await;
    assert_eq!(f.state()["tabs"][0]["browser"], "test");
    state = f.state();
    state["links"] = json!([personal, work]);
    state["compatible"] = json!(true);
    state["relay"] = json!("next");
    f.save(state.clone());
    f.restart();
    let mut a = f.connect("a");
    let listed = a.call("getTabs", json!({"type":"list_tabs"})).await;
    assert_eq!(listed["result"][0]["id"], tab, "{listed}");
    let before = f.calls("tabs");
    state["pair"] = json!("c9ae4a76-49e1-4e8e-a5e6-d6013b8a10b1");
    f.save(state.clone());
    f.restart();
    let mut a = f.connect("a");
    let refused = a.call("getTabs", json!({"type":"list_tabs"})).await;
    assert!(
        refused.to_string().contains("identity changed"),
        "{refused}"
    );
    state.as_object_mut().unwrap().remove("pair");
    for links in [
        json!([work]),
        json!([personal, personal]),
        json!([personal, {"id":"another","name":"TEST"}]),
        json!([{"id":"test","connected":false}]),
        json!([{"id":"test","protocolCompatible":false}]),
    ] {
        state["links"] = links;
        f.save(state.clone());
        assert!(a.call("createTab", json!({"type":"create_tab"})).await["error"].is_object());
        let report = f.runtime.shared.browse.get().unwrap().probe_status().await;
        assert!(!report.available_targets[0].available);
        assert!(
            f.runtime
                .high_level(
                    BrowserRequest::Open {
                        target: None,
                        url: None
                    },
                    context("mcp")
                )
                .await
                .is_err()
        );
        assert_eq!(f.calls("tabs"), before);
    }
    state["links"] = json!([{"id":"team"},personal]);
    f.save(state);
    a.observe(&tab).await;
    settings(&f, "browse_id = 'team'\nbrowse_name = 'Fixture'");
    f.restart();
    let mut b = f.connect("b");
    let info = b.call("getInfo", json!({})).await;
    assert_eq!(info["result"]["id"], "browse:team");
    assert!(!profile::binding_path(Some("team")).unwrap().exists());
    f.runtime
        .high_level(
            BrowserRequest::Open {
                target: None,
                url: None,
            },
            context("mcp"),
        )
        .await
        .unwrap();
    assert_eq!(f.state()["tabs"][1]["browser"], "team");
    assert_eq!(fs::read_to_string(&path).unwrap(), saved);
    settings(&f, "browse_name = 'Fixture'");
    f.restart();
    assert!(f.runtime.shared.browse.get().unwrap().browser_id().is_err());
    settings(&f, "");
    f.restart();
    assert_eq!(
        f.runtime
            .shared
            .browse
            .get()
            .unwrap()
            .browser_id()
            .unwrap()
            .0,
        "browse:test"
    );
}

#[tokio::test]
async fn browse_missing_or_ambiguous_pairing_never_creates_a_binding() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let mut state = f.state();
    for invalid in ["missing", "duplicate", "truncated", "alias", "pending"] {
        state["invalid"] = json!(invalid);
        f.save(state.clone());
        let result = a.call("createTab", json!({"type":"create_tab"})).await;
        assert!(result["error"].is_object(), "{result}");
        assert!(!result.to_string().contains("943e354e"));
    }
    assert_eq!(f.calls("tabs"), 0);
    assert!(!profile::binding_path(Some("test")).unwrap().exists());
}

#[tokio::test]
async fn browse_blank_separators_preserve_all_pairing_checks() {
    let f = Fixture::new();
    let mut a = f.connect("a");
    let mut state = f.state();
    state["spaced"] = json!(true);
    for legacy in [false, true] {
        state["legacy"] = json!(legacy);
        f.save(state.clone());
        let info = a.call("getInfo", json!({})).await;
        assert_eq!(info["result"]["id"], "browse:test", "{info}");
    }
    state["invalid"] = json!("duplicate");
    f.save(state);
    let refused = a.call("createTab", json!({"type":"create_tab"})).await;
    assert!(refused["error"].is_object(), "{refused}");
    assert_eq!(f.calls("tabs"), 0);
}

#[tokio::test]
async fn browse_rejects_recycled_profile_even_when_id_and_name_match() {
    let mut f = Fixture::new();
    let mut a = f.connect("a");
    a.open().await;
    let mut state = f.state();
    state["pair"] = json!("c9ae4a76-49e1-4e8e-a5e6-d6013b8a10b1");
    f.save(state);
    f.restart();
    let mut b = f.connect("b");
    let refused = b.call("createTab", json!({"type":"create_tab"})).await;
    assert!(refused["error"].is_object(), "{refused}");
    assert_eq!(f.calls("tabs.new"), 1);
}
