//! `tmrw app-server`: the core's [`Command`] and [`Event`] framed as JSON-RPC 2.0 (L15-9), on
//! a [`Transport`] of lines. Stdio is the first transport; the daemon adds a socket later.
//!
//! Requests: `session/start` `{cwd}` gives `{sessionId}`; `session/command` `{sessionId, command}`
//! sends a [`Command`] (the object of `Command`, tagged by `type`) and gives `{}`;
//! `session/close` `{sessionId}` ends the session. Every [`Event`] goes out as a `session/event`
//! notification `{sessionId, event}`.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{Value, json};
use tmrw_core::Command;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines, Stdin, Stdout};
use tokio::sync::mpsc;

use crate::acp::agent::Launch;
use crate::session::{Connection, Ending, Harness, Started};

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

/// Where the lines of the protocol come from and go to.
pub trait Transport: Send {
    /// The next line, or `None` when the peer is gone. Cancel safe.
    fn receive(&mut self) -> BoxFuture<'_, io::Result<Option<String>>>;
    fn send(&mut self, line: String) -> BoxFuture<'_, io::Result<()>>;
}

/// One message per line on stdin and stdout.
pub struct StdioTransport {
    lines: Lines<BufReader<Stdin>>,
    out: Stdout,
}

impl StdioTransport {
    pub fn new() -> Self {
        Self {
            lines: BufReader::new(tokio::io::stdin()).lines(),
            out: tokio::io::stdout(),
        }
    }
}

impl Default for StdioTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for StdioTransport {
    fn receive(&mut self) -> BoxFuture<'_, io::Result<Option<String>>> {
        Box::pin(self.lines.next_line())
    }

    fn send(&mut self, line: String) -> BoxFuture<'_, io::Result<()>> {
        Box::pin(async move {
            self.out.write_all(line.as_bytes()).await?;
            self.out.write_all(b"\n").await?;
            self.out.flush().await
        })
    }
}

/// A JSON-RPC error: a code and a message.
struct Failure {
    code: i64,
    message: String,
}

impl Failure {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

struct Live {
    commands: mpsc::Sender<Command>,
    harness: Harness,
}

/// The sessions a peer opened, served over one transport.
pub struct AppServer {
    launch: Arc<dyn Launch>,
    sessions: HashMap<String, Live>,
    out: mpsc::Sender<String>,
}

impl AppServer {
    /// Serves `transport` until the peer closes it, then ends its sessions.
    pub async fn serve(launch: Arc<dyn Launch>, mut transport: impl Transport) -> io::Result<()> {
        let (out, mut outgoing) = mpsc::channel(256);
        let mut server = Self {
            launch,
            sessions: HashMap::new(),
            out,
        };
        let result = loop {
            tokio::select! {
                line = transport.receive() => match line {
                    Ok(Some(line)) if line.trim().is_empty() => {}
                    Ok(Some(line)) => {
                        if let Some(reply) = server.handle(&line).await
                            && let Err(error) = transport.send(reply.to_string()).await
                        {
                            break Err(error);
                        }
                    }
                    Ok(None) => break Ok(()),
                    Err(error) => break Err(error),
                },
                Some(line) = outgoing.recv() => {
                    if let Err(error) = transport.send(line).await {
                        break Err(error);
                    }
                }
            }
        };
        for (_, live) in server.sessions.drain() {
            live.harness.shutdown(Ending::PromptInputExit).await;
        }
        result
    }

    /// The reply to one message, none for a notification.
    async fn handle(&mut self, line: &str) -> Option<Value> {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return Some(reply(
                Value::Null,
                Err(Failure::new(PARSE_ERROR, "parse error")),
            ));
        };
        let id = message.get("id").cloned();
        let method = message.get("method").and_then(Value::as_str);
        let (Some(method), true) = (method, message["jsonrpc"] == "2.0") else {
            return Some(reply(
                id.unwrap_or(Value::Null),
                Err(Failure::new(INVALID_REQUEST, "invalid request")),
            ));
        };
        let result = self.call(method, &message["params"]).await;
        id.map(|id| reply(id, result))
    }

    async fn call(&mut self, method: &str, params: &Value) -> Result<Value, Failure> {
        match method {
            "session/start" => self.start(params).await,
            "session/command" => self.command(params).await,
            "session/close" => self.close(params).await,
            other => Err(Failure::new(
                METHOD_NOT_FOUND,
                format!("unknown method {other}"),
            )),
        }
    }

    async fn start(&mut self, params: &Value) -> Result<Value, Failure> {
        let cwd = params["cwd"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_default();
        let Started {
            harness,
            connection:
                Connection {
                    commands,
                    mut events,
                },
            info,
            ..
        } = self
            .launch
            .open(cwd)
            .await
            .map_err(|message| Failure::new(INTERNAL_ERROR, message))?;
        let id = info.id;
        let out = self.out.clone();
        let session = id.clone();
        tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                let line = json!({
                    "jsonrpc": "2.0",
                    "method": "session/event",
                    "params": { "sessionId": session, "event": event },
                });
                if out.send(line.to_string()).await.is_err() {
                    break;
                }
            }
        });
        self.sessions.insert(id.clone(), Live { commands, harness });
        Ok(json!({ "sessionId": id }))
    }

    fn session(&self, params: &Value) -> Result<&Live, Failure> {
        let id = params["sessionId"].as_str().unwrap_or_default();
        self.sessions
            .get(id)
            .ok_or_else(|| Failure::new(INVALID_PARAMS, format!("unknown session {id}")))
    }

    async fn command(&mut self, params: &Value) -> Result<Value, Failure> {
        let live = self.session(params)?;
        let command = serde_json::from_value::<Command>(params["command"].clone())
            .map_err(|error| Failure::new(INVALID_PARAMS, format!("invalid command: {error}")))?;
        live.commands
            .send(command)
            .await
            .map_err(|_| Failure::new(INTERNAL_ERROR, "the session has ended"))?;
        Ok(json!({}))
    }

    async fn close(&mut self, params: &Value) -> Result<Value, Failure> {
        self.session(params)?;
        let id = params["sessionId"].as_str().unwrap_or_default();
        if let Some(live) = self.sessions.remove(id) {
            live.harness.shutdown(Ending::PromptInputExit).await;
        }
        Ok(json!({}))
    }
}

fn reply(id: Value, result: Result<Value, Failure>) -> Value {
    match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(Failure { code, message }) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message },
        }),
    }
}
