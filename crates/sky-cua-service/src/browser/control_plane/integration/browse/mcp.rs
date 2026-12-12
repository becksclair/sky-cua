//! One short-lived stdio client per scheduled operation. The user's relay
//! outlives the client. A failed exchange never resumes on a second stream.
use std::{collections::HashSet, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};

const MAX_LINE: u64 = 20 * 1024 * 1024;

pub(super) struct Client {
    _child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    sequence: u64,
    pub tools: HashSet<String>,
    pub sent_mutation: bool,
    pub version: String,
}

impl Client {
    pub async fn connect(binary: &str) -> Result<Self> {
        let mut child = Command::new(binary)
            .args(["mcp", "--tools", "plain"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
            .kill_on_drop(true).spawn()
            .context("Cannot start Browse. Install OpenCode Browse or set [browser_control].browse_binary to its absolute path")?;
        let mut client = Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            _child: child,
            sequence: 0,
            tools: HashSet::new(),
            sent_mutation: false,
            version: String::new(),
        };
        let init = client
            .request(
                "initialize",
                json!({
                    "protocolVersion":"2025-11-25","capabilities":{},
                    "clientInfo":{"name":"sky-cua","version":env!("CARGO_PKG_VERSION")}
                }),
            )
            .await?;
        let server = &init["serverInfo"];
        client.version = server["version"].as_str().unwrap_or_default().into();
        ensure!(
            server["name"] == "browse" && client.version.starts_with("0.4."),
            "Expected Browse 0.4.x with plain MCP tools"
        );
        client
            .send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .await?;
        let list = client.request("tools/list", json!({})).await?;
        client.tools = list["tools"]
            .as_array()
            .context("Malformed Browse tools/list")?
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(String::from))
            .collect();
        ensure!(
            client.tools.contains("tabs") && client.tools.contains("status"),
            "Browse plain tools unavailable. Check tools/list for status and tabs"
        );
        Ok(client)
    }

    async fn send(&mut self, message: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(b'\n');
        self.input.write_all(&bytes).await?;
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        self.sequence += 1;
        let id = self.sequence;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let mut line = Vec::new();
            (&mut self.output)
                .take(MAX_LINE)
                .read_until(b'\n', &mut line)
                .await?;
            ensure!(
                line.last() == Some(&b'\n'),
                "Browse disconnected or exceeded its response limit"
            );
            let mut message: Value =
                serde_json::from_slice(&line).context("Malformed Browse response")?;
            if message.get("id").is_none() && message["method"].is_string() {
                continue;
            }
            ensure!(
                message["jsonrpc"] == "2.0" && message["id"] == id && message["result"].is_object(),
                "Browse MCP request failed or response id changed"
            );
            return Ok(message["result"].take());
        }
    }

    pub async fn call(&mut self, name: &str, args: Value, mutation: bool) -> Result<Value> {
        ensure!(self.tools.contains(name), "Browse tool unavailable: {name}");
        let previous_mutation = self.sent_mutation;
        self.sent_mutation |= mutation;
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            self.request("tools/call", json!({"name":name,"arguments":args})),
        )
        .await??;
        if result["isError"] == true {
            // Browse 0.4.x sends errors as text even for tools with an output schema.
            // A relay failure after dispatch is still ambiguous. Only recognize
            // confirmed refusals and terminal handoff outcomes.
            let text = result["content"][0]["text"].as_str().unwrap_or_default();
            if name == "handoff"
                && let Some(reply) = result
                    .get("structuredContent")
                    .cloned()
                    .or_else(|| serde_json::from_str::<Value>(text).ok())
                && let Some(outcome @ ("timeout" | "closed" | "cancelled")) =
                    reply["outcome"].as_str()
            {
                self.sent_mutation = previous_mutation;
                bail!("Browse handoff ended: {outcome}. Check the tab before continuing")
            }
            if text.starts_with("browse blocked ") {
                self.sent_mutation = previous_mutation;
            }
            bail!(
                "Browse rejected {name}. Check tab access, site restrictions and handoff state before continuing"
            );
        }
        let content = result["content"]
            .as_array()
            .context("Missing Browse tool content")?;
        if name == "screenshot" {
            return content
                .iter()
                .find(|item| {
                    item["type"] == "image"
                        && item["mimeType"] == "image/png"
                        && item["data"].is_string()
                })
                .cloned()
                .context("Browse returned no PNG");
        }
        if name != "snapshot" && result["structuredContent"].is_object() {
            return Ok(result["structuredContent"].clone());
        }
        let text = content
            .iter()
            .find_map(|part| part["text"].as_str())
            .context("Missing Browse tool text")?;
        if name == "snapshot" {
            return Ok(json!(text));
        }
        serde_json::from_str(text).context("Malformed Browse tool result")
    }
}
