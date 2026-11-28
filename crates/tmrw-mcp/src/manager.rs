use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use rmcp::RoleClient;
use rmcp::model::CallToolRequestParams;
use rmcp::service::{Peer, RunningServiceCancellationToken};
use serde_json::Value;
use tmrw_provider::ToolSpec;
use tmrw_tools::Tool;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::config::{self, Paths, Scope, Transport};
use crate::connect::{Client, Connected, connect};
use crate::output;

const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Claude Code cuts tool descriptions here.
const MAX_DESCRIPTION_CHARS: usize = 2_048;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

pub struct Settings {
    pub paths: Paths,
    /// `--mcp-config` values: files or inline JSON.
    pub config: Vec<String>,
    /// `--strict-mcp-config`: only `config` is used.
    pub strict: bool,
    /// The environment: `${VAR}` in configs, `MCP_TIMEOUT`, `MCP_TOOL_TIMEOUT`, `MAX_MCP_OUTPUT_TOKENS`.
    pub env: HashMap<String, String>,
    /// How long to wait before each attempt to bring back a stdio server that died.
    pub reconnect_delays: Vec<Duration>,
}

impl Settings {
    pub fn new(cwd: PathBuf, env: HashMap<String, String>) -> Self {
        Self {
            paths: Paths::from_env(cwd, &env),
            config: Vec::new(),
            strict: false,
            env,
            reconnect_delays: vec![
                Duration::from_secs(2),
                Duration::from_secs(10),
                Duration::from_secs(30),
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Connected,
    /// The server died and is being brought back.
    Reconnecting,
    /// Holds why: it never started, or could not be brought back.
    Failed(String),
    /// Cut on purpose: it stays cut.
    Disabled,
}

/// The servers of a session. Their tools are exposed as deferred [`McpTool`]s.
pub struct Manager {
    shared: Arc<Shared>,
    supervisors: Vec<JoinHandle<()>>,
    tools: Vec<McpTool>,
    pub warnings: Vec<String>,
}

struct Shared {
    servers: BTreeMap<String, Server>,
    startup_timeout: Duration,
    tool_timeout: Option<Duration>,
    max_tokens: usize,
    reconnect_delays: Vec<Duration>,
}

struct Server {
    scope: Scope,
    transport: Option<Transport>,
    state: Mutex<State>,
    /// Set by `disable` and `shutdown`, never cleared.
    stopped: AtomicBool,
    wake: Notify,
}

struct State {
    status: Status,
    peer: Option<Peer<RoleClient>>,
    cancel: Option<RunningServiceCancellationToken>,
}

impl Server {
    fn set(&self, status: Status) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.status = status;
        state.peer = None;
        state.cancel = None;
    }

    /// Puts a live connection in the state. Returns it back when the server was stopped meanwhile.
    fn publish(&self, client: &Client) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if self.stopped.load(Ordering::SeqCst) {
            client.cancellation_token().cancel();
            return false;
        }
        state.status = Status::Connected;
        state.peer = Some(client.peer().clone());
        state.cancel = Some(client.cancellation_token());
        true
    }

    fn status(&self) -> Status {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .status
            .clone()
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cancel) = state.cancel.take() {
            cancel.cancel();
        }
        state.status = Status::Disabled;
        state.peer = None;
        drop(state);
        self.wake.notify_one();
    }
}

impl Manager {
    /// Reads the configs and connects every server at once, each within `MCP_TIMEOUT`. A server
    /// that fails is reported by [`Self::status`], not here; `Err` is an unreadable `--mcp-config`.
    pub async fn start(settings: Settings) -> Result<Self, String> {
        let config = config::load(
            &settings.paths,
            &settings.config,
            settings.strict,
            &settings.env,
        )?;
        let number = |key: &str| {
            settings
                .env
                .get(key)
                .and_then(|value| value.parse::<u64>().ok())
        };
        let startup_timeout =
            number("MCP_TIMEOUT").map_or(DEFAULT_STARTUP_TIMEOUT, Duration::from_millis);

        let attempts = config.servers.iter().map(|server| async {
            match &server.transport {
                Ok(transport) => connect(&server.name, transport, startup_timeout).await,
                Err(error) => Err(error.clone()),
            }
        });
        let results = futures::future::join_all(attempts).await;

        let mut servers = BTreeMap::new();
        let mut live = Vec::new();
        for (declared, result) in config.servers.into_iter().zip(results) {
            let (status, connected) = match result {
                Ok(connected) => (Status::Connected, Some(connected)),
                Err(error) => (Status::Failed(error), None),
            };
            let server = Server {
                scope: declared.scope,
                transport: declared.transport.ok(),
                state: Mutex::new(State {
                    status,
                    peer: None,
                    cancel: None,
                }),
                stopped: AtomicBool::new(false),
                wake: Notify::new(),
            };
            if let Some(connected) = connected {
                server.publish(&connected.client);
                live.push((declared.name.clone(), connected));
            }
            servers.insert(declared.name, server);
        }
        let shared = Arc::new(Shared {
            servers,
            startup_timeout,
            tool_timeout: number("MCP_TOOL_TIMEOUT").map(Duration::from_millis),
            max_tokens: number("MAX_MCP_OUTPUT_TOKENS")
                .map_or(output::DEFAULT_MAX_TOKENS, |tokens| tokens as usize),
            reconnect_delays: settings.reconnect_delays,
        });

        let mut tools = Vec::new();
        let mut supervisors = Vec::new();
        for (
            name,
            Connected {
                client,
                tools: listed,
            },
        ) in live
        {
            tools.extend(
                listed
                    .into_iter()
                    .map(|tool| McpTool::new(&shared, &name, &tool)),
            );
            supervisors.push(tokio::spawn(supervise(shared.clone(), name, client)));
        }
        tools.sort_by(|a, b| a.spec.name.cmp(&b.spec.name));
        Ok(Self {
            shared,
            supervisors,
            tools,
            warnings: config.warnings,
        })
    }

    /// The tools of the servers that connected, by name.
    pub fn tools(&self) -> Vec<McpTool> {
        self.tools.clone()
    }

    /// Every declared server with its scope and state, by name.
    pub fn servers(&self) -> Vec<(String, Scope, Status)> {
        self.shared
            .servers
            .iter()
            .map(|(name, server)| (name.clone(), server.scope, server.status()))
            .collect()
    }

    pub fn status(&self, name: &str) -> Option<Status> {
        self.shared.servers.get(name).map(Server::status)
    }

    /// What the system prompt tells the model about the deferred tools, or `None` without any.
    /// Only server names: the prompt is part of the cached prefix and must not change with the
    /// tools a server lists.
    pub fn note(&self) -> Option<String> {
        let names = self
            .shared
            .servers
            .iter()
            .filter(|(_, server)| server.status() == Status::Connected)
            .filter(|(name, _)| self.tools.iter().any(|tool| tool.server == **name))
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        (!names.is_empty()).then(|| {
            format!(
                "MCP servers are connected: {}. Their tools are deferred: you load one with \
                 ToolSearch before calling it.",
                names.join(", ")
            )
        })
    }

    /// Cuts a server on purpose. It is not reconnected.
    pub fn disable(&self, name: &str) {
        if let Some(server) = self.shared.servers.get(name) {
            server.stop();
        }
    }

    /// Closes every connection and waits for the server processes to exit.
    pub async fn shutdown(self) {
        self.shared.servers.values().for_each(Server::stop);
        let supervisors = futures::future::join_all(self.supervisors);
        let _ = tokio::time::timeout(SHUTDOWN_GRACE, supervisors).await;
    }
}

/// Waits for the connection to end. A stdio server that dies is brought back after each of the
/// configured delays (2 s, 10 s, 30 s); one that was cut on purpose is not.
async fn supervise(shared: Arc<Shared>, name: String, mut client: Client) {
    let server = &shared.servers[&name];
    loop {
        let _ = client.waiting().await;
        if server.stopped.load(Ordering::SeqCst) {
            return;
        }
        let Some(transport @ Transport::Stdio { .. }) = &server.transport else {
            server.set(Status::Failed("the connection closed".into()));
            return;
        };
        server.set(Status::Reconnecting);
        let mut last = String::new();
        let mut revived = None;
        for delay in &shared.reconnect_delays {
            tokio::select! {
                () = tokio::time::sleep(*delay) => {}
                () = server.wake.notified() => {}
            }
            if server.stopped.load(Ordering::SeqCst) {
                return;
            }
            match connect(&name, transport, shared.startup_timeout).await {
                Ok(connected) => {
                    revived = Some(connected.client);
                    break;
                }
                Err(error) => last = error,
            }
        }
        let Some(next) = revived else {
            server.set(Status::Failed(format!(
                "the server died and {} attempts to reconnect failed: {last}",
                shared.reconnect_delays.len()
            )));
            return;
        };
        if !server.publish(&next) {
            return;
        }
        client = next;
    }
}

/// A tool of an MCP server, named `mcp__<server>__<tool>`.
#[derive(Clone)]
pub struct McpTool {
    shared: Arc<Shared>,
    server: String,
    /// The name the server knows.
    original: String,
    spec: ToolSpec,
}

impl McpTool {
    fn new(shared: &Arc<Shared>, server: &str, tool: &rmcp::model::Tool) -> Self {
        let description = tool.description.as_deref().unwrap_or_default();
        Self {
            shared: shared.clone(),
            server: server.to_string(),
            original: tool.name.to_string(),
            spec: ToolSpec {
                defer_loading: false,
                name: format!("mcp__{}__{}", normalize(server), normalize(&tool.name)),
                description: description.chars().take(MAX_DESCRIPTION_CHARS).collect(),
                input_schema: Value::Object((*tool.input_schema).clone()),
            },
        }
    }
}

/// Claude Code keeps letters, digits, `_` and `-` in the names, and turns the rest into `_`.
fn normalize(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

impl Tool for McpTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            let server = &self.shared.servers[&self.server];
            let peer = {
                let state = server.state.lock().unwrap_or_else(PoisonError::into_inner);
                match (&state.status, &state.peer) {
                    (Status::Connected, Some(peer)) => peer.clone(),
                    (Status::Reconnecting, _) => {
                        return Err(format!(
                            "MCP server {} died and is being reconnected. Try again in a few seconds.",
                            self.server
                        ));
                    }
                    (Status::Failed(why), _) => {
                        return Err(format!(
                            "MCP server {} is not connected: {why}",
                            self.server
                        ));
                    }
                    _ => return Err(format!("MCP server {} is disabled.", self.server)),
                }
            };
            let mut params = CallToolRequestParams::new(self.original.clone());
            params.arguments = match input {
                Value::Object(arguments) => Some(arguments),
                Value::Null => None,
                _ => return Err("The tool input must be a JSON object.".into()),
            };
            let call = peer.call_tool(params);
            let result = match self.shared.tool_timeout {
                Some(limit) => tokio::time::timeout(limit, call).await.map_err(|_| {
                    format!(
                        "{} timed out after {} ms",
                        self.spec.name,
                        limit.as_millis()
                    )
                })?,
                None => call.await,
            }
            .map_err(|error| format!("{} failed: {error}", self.spec.name))?;
            let (text, is_error) = output::render(&result);
            let text = output::limit(text, self.shared.max_tokens).await;
            if is_error { Err(text) } else { Ok(text) }
        })
    }
}
