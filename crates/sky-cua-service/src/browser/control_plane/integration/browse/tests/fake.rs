//! In-process Browse peer with the behavior of `fixture.py`.
//!
//! It speaks the same newline-delimited JSON-RPC over an in-memory pipe, so
//! `Client` runs unchanged. `process::fake_matches_the_subprocess_fixture`
//! keeps the two peers in step.
use super::super::mcp::{Cli, Connection};
use super::*;
use std::sync::Mutex;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream},
    sync::watch,
    task::JoinSet,
};

const TOOLS: [&str; 10] = [
    "status",
    "tabs",
    "snapshot",
    "screenshot",
    "click",
    "execute",
    "type",
    "press",
    "navigate",
    "handoff",
];
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

/// State shared by every connection, like the fixture's directory.
pub(super) struct FakeBrowse {
    state: Mutex<Value>,
    calls: Mutex<Vec<String>>,
    inputs: Mutex<Vec<Value>>,
    pub held: watch::Sender<bool>,
    pub released: watch::Sender<bool>,
}

/// The peer exited without answering.
struct Exited;

fn flag(state: &Value, key: &str) -> bool {
    state[key] == true
}

fn take_flag(state: &mut Value, key: &str) -> bool {
    state
        .as_object_mut()
        .unwrap()
        .remove(key)
        .is_some_and(|value| value == true)
}

fn tabs(state: &mut Value) -> &mut Vec<Value> {
    state["tabs"].as_array_mut().unwrap()
}

fn tab_index(state: &Value, args: &Value) -> usize {
    state["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .position(|tab| args["tab"] == *tab.get("id").unwrap_or(&tab["tab"]))
        .expect("known tab")
}

pub(super) fn merge(target: &mut Value, source: &Value) {
    target
        .as_object_mut()
        .unwrap()
        .extend(source.as_object().unwrap().clone());
}

fn refusal(text: impl Into<String>) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":text.into()}]})
}

impl FakeBrowse {
    pub fn new(state: Value) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
            calls: Mutex::default(),
            inputs: Mutex::default(),
            held: watch::Sender::new(false),
            released: watch::Sender::new(false),
        })
    }

    pub fn state(&self) -> Value {
        self.state.lock().unwrap().clone()
    }

    pub fn save(&self, state: Value) {
        *self.state.lock().unwrap() = state;
    }

    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    pub fn inputs(&self) -> Vec<Value> {
        self.inputs.lock().unwrap().clone()
    }

    /// One peer process. Like the fixture, it reads the state once at startup
    /// and writes back its own copy.
    async fn serve(self: Arc<Self>, mut state: Value, stream: DuplexStream) {
        let (input, mut output) = tokio::io::split(stream);
        let mut lines = BufReader::new(input).lines();
        let mut previous = Value::Null;
        while let Some(line) = lines.next_line().await.unwrap() {
            let message: Value = serde_json::from_str(&line).unwrap();
            let Some(id) = message.get("id") else {
                continue;
            };
            let params = &message["params"];
            let result = match message["method"].as_str().unwrap() {
                "initialize" => json!({"serverInfo":{"name":"browse","version":"0.4.0"}}),
                "tools/list" => list_tools(&state),
                _ => {
                    let tool = params["name"].as_str().unwrap();
                    let args = &params["arguments"];
                    self.log(&state, &mut previous, tool, args);
                    match self.call(&mut state, tool, args).await {
                        Ok(result) => result,
                        Err(Exited) => return,
                    }
                }
            };
            let mut reply = json!({"jsonrpc":"2.0","id":id,"result":result}).to_string();
            reply.push('\n');
            output.write_all(reply.as_bytes()).await.unwrap();
        }
    }

    fn log(&self, state: &Value, previous: &mut Value, tool: &str, args: &Value) {
        if flag(state, "trace_inputs") && matches!(tool, "click" | "type") {
            let input = json!([previous, tool, args]);
            self.inputs.lock().unwrap().push(input);
        }
        *previous = json!([tool, args]);

        let mut calls = self.calls.lock().unwrap();
        calls.push(tool.into());
        if tool == "tabs" {
            calls.push(format!("tabs.{}", args["action"].as_str().unwrap()));
        }
    }

    async fn call(&self, state: &mut Value, tool: &str, args: &Value) -> Result<Value, Exited> {
        let action = args["action"].as_str().unwrap_or_default();
        let by_selector = tool == "click" && args.get("selector").is_some();
        let matches = state.get("matches").map_or(1, |n| n.as_u64().unwrap());
        let value = match tool {
            "status" => self.status(state)?,
            "tabs" => self.tabs(state, action, args)?,
            "snapshot" => {
                let body = state["body"].as_str().unwrap_or_default();
                json!(format!("- button \"Increment\" [ref=e1]\n{body}"))
            }
            "execute" => {
                let tab = &state["tabs"][tab_index(state, args)]["tab"];
                let selector = args["code"]
                    .as_str()
                    .and_then(|code| code.strip_prefix("return await page.locator("))
                    .and_then(|code| code.strip_suffix(").count()"))
                    .expect("a locator count");
                let selector: Value = serde_json::from_str(selector).unwrap();
                assert_eq!(selector, state["selector"]);
                state
                    .get("count_reply")
                    .cloned()
                    .unwrap_or_else(|| json!(format!("tab: {tab}\n\n{matches}\n\nPage: 123")))
            }
            "click" if by_selector => {
                tab_index(state, args);
                if flag(state, "disconnect") {
                    return Err(Exited);
                }
                assert!(["ref", "x", "y"].iter().all(|key| args.get(key).is_none()));
                assert_eq!(args["selector"], state["selector"]);
                json!({"clicked":args["selector"]})
            }
            "click" => {
                assert!(args["ref"] == "e1" || args.get("x").is_some());
                if flag(state, "disconnect") {
                    return Err(Exited);
                }
                if flag(state, "pause") {
                    tokio::time::sleep(Duration::from_secs(20)).await;
                }
                json!({"outcome":"ok"})
            }
            "screenshot" => Value::Null,
            _ => {
                assert!(TOOLS.contains(&tool));
                json!({"outcome":"continued"})
            }
        };

        if state["hold"] == tool && (tool != "tabs" || action == "new") {
            self.held.send_replace(true);
            let mut released = self.released.subscribe();
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                released.wait_for(|released| *released),
            )
            .await;
        }

        if matches!(tool, "navigate" | "click") && flag(state, "site_denied") {
            return Ok(refusal("browse blocked Page.navigate: site restricted"));
        }
        if by_selector && matches != 1 {
            return Ok(refusal(if matches == 0 {
                "No element matches selector X".to_owned()
            } else {
                format!("Selector X matches {matches} elements; it must match one. PRIVATE")
            }));
        }
        if tool == "handoff" && flag(state, "timeout") {
            return Ok(refusal(r#"{"outcome":"timeout"}"#));
        }
        let content = if tool == "screenshot" {
            json!({"type":"image","mimeType":"image/png","data":PNG})
        } else {
            let text = value.as_str().map_or_else(|| value.to_string(), Into::into);
            json!({"type":"text","text":text})
        };
        Ok(json!({"content":[content]}))
    }

    fn status(&self, state: &mut Value) -> Result<Value, Exited> {
        if take_flag(state, "lose_status") {
            self.save(state.clone());
            return Err(Exited);
        }
        let profile = json!({
            "id":"test","name":state["profile"].as_str().unwrap_or("Fixture"),
            "version":"0.4.0","connected":true,"driver":"cdp-extension","transport":"extension"
        });
        let links = state.get("links").cloned().unwrap_or(json!([{}]));
        let browsers: Vec<_> = links
            .as_array()
            .unwrap()
            .iter()
            .map(|link| {
                let mut browser = profile.clone();
                merge(&mut browser, link);
                browser
            })
            .collect();
        Ok(json!({
            "extension":{
                "connected":true,
                "protocolCompatible":state.get("compatible").unwrap_or(&json!(true)),
                "browsers":browsers
            },
            "relay":{"instanceId":state["relay"],"version":"0.4.0"},
            "tabs":state["tabs"]
        }))
    }

    fn tabs(&self, state: &mut Value, action: &str, args: &Value) -> Result<Value, Exited> {
        match action {
            "list" => {
                if take_flag(state, "lose_list") {
                    if take_flag(state, "restart") {
                        state["relay"] = json!("restarted");
                    }
                    if let Some(replacement) = state.get("replacement").cloned() {
                        merge(tabs(state).last_mut().unwrap(), &replacement);
                    }
                    self.save(state.clone());
                    return Err(Exited);
                }
                let mut rows = tabs(state).clone();
                for row in &mut rows {
                    row.as_object_mut().unwrap().remove("targetId");
                }
                Ok(json!({"tabs":rows}))
            }
            "new" => {
                assert!(args["browser"] == "test" || args["browser"] == "team");
                let count = tabs(state).len();
                let value = json!({
                    "browser":args["browser"],"id":args["id"],"tab":count + 1,
                    "lent":false,"url":args["url"]
                });
                // The relay reports targetId on status, not in the creation reply.
                let mut tab = value.clone();
                let target = char::from(b'A' + u8::try_from(count).unwrap());
                tab["targetId"] = json!(target);
                tabs(state).push(tab);
                if take_flag(state, "lose_status_after_new") {
                    state["lose_status"] = json!(true);
                }
                self.save(state.clone());
                if flag(state, "lose_new") {
                    return Err(Exited);
                }
                Ok(value)
            }
            "close" => {
                let index = tab_index(state, args);
                let tab = tabs(state).remove(index);
                self.save(state.clone());
                if flag(state, "lose_close") {
                    return Err(Exited);
                }
                let outcome = if tab["lent"] == true {
                    "released"
                } else {
                    "closed"
                };
                Ok(json!({outcome:[tab["tab"]]}))
            }
            _ => panic!("unexpected tabs action {action}"),
        }
    }
}

fn list_tools(state: &Value) -> Value {
    let tools: Vec<_> = TOOLS
        .iter()
        .filter(|tool| state["disabled"] != **tool)
        .map(|tool| {
            let inputs: &[&str] = match *tool {
                "click" => &[
                    "tab",
                    "selector",
                    "button",
                    "clickCount",
                    "modifiers",
                    "force",
                    "timeout",
                ],
                "execute" => &["tab", "code", "timeoutMs"],
                _ => &[],
            };
            let properties: serde_json::Map<_, _> = inputs
                .iter()
                .filter(|key| state["missing"] != **key)
                .map(|key| ((*key).to_owned(), json!({"type":"string"})))
                .collect();
            json!({"name":tool,"inputSchema":{"properties":properties}})
        })
        .collect();
    json!({"tools":tools})
}

#[async_trait::async_trait]
impl Cli for Arc<FakeBrowse> {
    fn mcp(&self, _: &str) -> Result<Connection> {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let mut peer = JoinSet::new();
        peer.spawn(self.clone().serve(self.state(), server));
        let (output, input) = tokio::io::split(client);
        Ok(Connection {
            input: Box::new(input),
            output: Box::new(output),
            peer: Box::new(peer),
        })
    }

    async fn pairings(&self, _: &str) -> Result<Vec<u8>> {
        let state = self.state();
        let invalid = state["invalid"].as_str().unwrap_or_default();
        let test_key = state["pair"]
            .as_str()
            .unwrap_or("943e354e-5a28-4aeb-98e9-049605ab9302");
        let mut list = String::new();
        for (slug, key) in [
            ("team", "f9c7cd53-04f8-4ebb-ae2d-de02f50532b2"),
            ("test", test_key),
        ] {
            if invalid == "missing" && slug == "test" {
                break;
            }
            let heading = match (invalid, slug) {
                ("pending", "team") => "(not connected yet)".to_owned(),
                ("alias", "team") => "team  Test".to_owned(),
                _ => format!("{slug}  Fixture"),
            };
            for _ in 0..if invalid == "duplicate" { 2 } else { 1 } {
                list += &format!("{heading}\n  profile    {key}\n  paired     yesterday\n");
                if invalid != "truncated" {
                    list += "  last seen  today\n";
                }
                if flag(&state, "spaced") {
                    list.push('\n');
                }
            }
        }
        if flag(&state, "legacy") {
            list += "\nThe shared pairing code of an earlier version is still accepted.\n";
        }
        Ok(list.into_bytes())
    }
}
