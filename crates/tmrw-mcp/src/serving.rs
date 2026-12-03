//! `tmrw mcp serve`: the tools of the core offered to an MCP client over stdio or HTTP, as Claude
//! Code's serve mode does. Nobody can approve a call here: the [`Gate`] refuses what would ask.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tmrw_tools::Tool;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL: &str = "2025-06-18";
const LIST_CHANGED: &str = "notifications/tools/list_changed";
/// Fields of a call that stand for a privilege the client may not claim in this mode.
const PRIVILEGED: [&str; 1] = ["dangerouslyDisableSandbox"];

/// What decides whether a call may run: the permissions of the folder.
pub trait Gate: Send + Sync {
    /// `Err` is the text of the refusal. What would ask is refused too: nobody can answer.
    fn check(&self, tool: &str, input: &Value) -> Result<(), String>;
}

/// `--result-format`: what the content of a result holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultFormat {
    /// The text the tool returns, with the same text as `structuredContent`.
    Raw,
    /// The text only, as the model would read it.
    Rendered,
}

pub struct ToolServer {
    tools: Vec<Arc<dyn Tool>>,
    gate: Arc<dyn Gate>,
    format: ResultFormat,
    verbose: bool,
}

impl ToolServer {
    pub fn new(
        tools: Vec<Arc<dyn Tool>>,
        gate: Arc<dyn Gate>,
        format: ResultFormat,
        verbose: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            tools,
            gate,
            format,
            verbose,
        })
    }

    /// What goes back for one message: the response, then a `tools/list_changed` after a refusal.
    async fn handle(&self, message: Value) -> Vec<Value> {
        let Some(method) = message["method"].as_str() else {
            return Vec::new();
        };
        let Some(id) = message.get("id").cloned() else {
            return Vec::new();
        };
        let reply = |result: Value| json!({ "jsonrpc": "2.0", "id": id, "result": result });
        match method {
            "initialize" => vec![reply(json!({
                "protocolVersion": PROTOCOL,
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": { "name": "tmrw", "version": env!("CARGO_PKG_VERSION") },
            }))],
            "ping" => vec![reply(json!({}))],
            "tools/list" => vec![reply(json!({ "tools": self.listing() }))],
            "tools/call" => {
                let (mut result, refused) = self.call(&message["params"]).await;
                if let Some(meta) = message["params"].get("_meta").filter(|m| m.is_object()) {
                    result["_meta"] = meta.clone();
                }
                let mut out = vec![reply(result)];
                if refused {
                    out.push(json!({ "jsonrpc": "2.0", "method": LIST_CHANGED }));
                }
                out
            }
            _ => vec![json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {method}") },
            })],
        }
    }

    fn listing(&self) -> Vec<Value> {
        self.tools
            .iter()
            .map(|tool| {
                let mut spec = tool.spec();
                for field in PRIVILEGED {
                    if let Some(properties) = spec.input_schema["properties"].as_object_mut() {
                        properties.remove(field);
                    }
                }
                json!({
                    "name": spec.name,
                    "description": spec.description,
                    "inputSchema": spec.input_schema,
                })
            })
            .collect()
    }

    /// The result of a call, and whether the policy refused it.
    async fn call(&self, params: &Value) -> (Value, bool) {
        let name = params["name"].as_str().unwrap_or_default();
        let Some(tool) = self.tools.iter().find(|tool| tool.spec().name == name) else {
            return (failure(format!("Unknown tool: {name}")), false);
        };
        let mut input = params["arguments"].clone();
        if let Some(fields) = input.as_object_mut() {
            for field in PRIVILEGED {
                if fields.remove(field).is_some() && self.verbose {
                    eprintln!("[serve-mode] ignoring {field}: commands always run sandboxed");
                }
            }
        } else {
            input = json!({});
        }
        if let Err(refusal) = self.gate.check(name, &input) {
            return (failure(refusal), true);
        }
        match tool.call(input).await {
            Ok(text) => (self.success(text), false),
            Err(text) => (failure(text), false),
        }
    }

    fn success(&self, text: String) -> Value {
        let mut result = json!({ "content": [{ "type": "text", "text": text }] });
        if self.format == ResultFormat::Raw {
            result["structuredContent"] = json!({ "result": text });
        }
        result
    }

    /// Serves one client on stdin and stdout until it closes them.
    pub async fn serve_stdio(self: Arc<Self>) -> std::io::Result<()> {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        let mut out = tokio::io::stdout();
        while let Some(line) = lines.next_line().await? {
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            for reply in self.handle(message).await {
                out.write_all(format!("{reply}\n").as_bytes()).await?;
            }
            out.flush().await?;
        }
        Ok(())
    }

    /// Serves over HTTP on 127.0.0.1 (`port` 0 picks a free one): `POST /mcp` with the bearer
    /// `token`, `GET /health`. `bound` tells the port once it listens.
    pub async fn serve_http(
        self: Arc<Self>,
        port: u16,
        token: String,
        bound: impl FnOnce(u16),
    ) -> std::io::Result<()> {
        let listener =
            tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).await?;
        bound(listener.local_addr()?.port());
        let app = Router::new()
            .route("/health", get(|| async { "ok" }))
            .route("/mcp", post(rpc))
            .with_state((self, Arc::<str>::from(token)));
        axum::serve(listener, app).await
    }
}

async fn rpc(
    State((server, token)): State<(Arc<ToolServer>, Arc<str>)>,
    headers: HeaderMap,
    Json(message): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if given != Some(&*token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Unauthorized" })),
        );
    }
    match server.handle(message).await.into_iter().next() {
        Some(reply) => (StatusCode::OK, Json(reply)),
        None => (StatusCode::ACCEPTED, Json(Value::Null)),
    }
}

fn failure(text: String) -> Value {
    json!({ "isError": true, "content": [{ "type": "text", "text": text }] })
}
