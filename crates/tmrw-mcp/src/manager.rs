use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;

use crate::config::{self, Declared, Paths, Scope};
use crate::connect::{Connected, connect};
use crate::output;
use crate::server::{Server, Supervisor};
use crate::tool::McpTool;

pub use crate::server::Status;

const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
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

/// The time and size limits that the environment sets.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    /// `MCP_TIMEOUT`: what a server has to connect.
    pub(crate) startup_timeout: Duration,
    /// `MCP_TOOL_TIMEOUT`: what a tool call has to answer, unlimited without it.
    pub(crate) tool_timeout: Option<Duration>,
    /// `MAX_MCP_OUTPUT_TOKENS`: what a result may hold before it goes to a file.
    pub(crate) max_tokens: usize,
}

impl Limits {
    fn from_env(env: &HashMap<String, String>) -> Self {
        let number = |key: &str| env.get(key).and_then(|value| value.parse::<u64>().ok());
        Self {
            startup_timeout: number("MCP_TIMEOUT")
                .map_or(DEFAULT_STARTUP_TIMEOUT, Duration::from_millis),
            tool_timeout: number("MCP_TOOL_TIMEOUT").map(Duration::from_millis),
            max_tokens: number("MAX_MCP_OUTPUT_TOKENS")
                .map_or(output::DEFAULT_MAX_TOKENS, |tokens| tokens as usize),
        }
    }
}

/// A declared server with its scope and state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub name: String,
    pub scope: Scope,
    pub status: Status,
}

/// The servers of a session. Their tools are exposed as deferred [`McpTool`]s.
pub struct Manager {
    servers: BTreeMap<String, Arc<Server>>,
    supervisors: Vec<JoinHandle<()>>,
    tools: Vec<McpTool>,
    warnings: Vec<String>,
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
        let limits = Limits::from_env(&settings.env);
        let delays: Arc<[Duration]> = settings.reconnect_delays.into();

        let attempts = config.servers.into_iter().map(|declared| async move {
            let Declared {
                name,
                scope,
                transport,
            } = declared;
            let outcome = match transport {
                Ok(transport) => connect(&name, &*transport, limits.startup_timeout)
                    .await
                    .map(|connected| (transport, connected)),
                Err(error) => Err(error),
            };
            (name, scope, outcome)
        });

        let mut servers = BTreeMap::new();
        let mut tools = Vec::new();
        let mut supervisors = Vec::new();
        for (name, scope, outcome) in futures::future::join_all(attempts).await {
            let server = match outcome {
                Ok((
                    transport,
                    Connected {
                        client,
                        tools: listed,
                    },
                )) => {
                    let server = Arc::new(Server::new(name.clone(), scope, Ok(&client)));
                    tools.extend(
                        listed
                            .iter()
                            .map(|tool| McpTool::new(&server, limits, tool)),
                    );
                    let supervisor = Supervisor::new(
                        server.clone(),
                        transport,
                        limits.startup_timeout,
                        delays.clone(),
                    );
                    supervisors.push(tokio::spawn(supervisor.run(client)));
                    server
                }
                Err(error) => Arc::new(Server::new(name.clone(), scope, Err(error))),
            };
            servers.insert(name, server);
        }
        tools.sort_by(|a, b| a.name().cmp(b.name()));
        Ok(Self {
            servers,
            supervisors,
            tools,
            warnings: config.warnings,
        })
    }

    /// The tools of the servers that connected, by name.
    pub fn tools(&self) -> Vec<McpTool> {
        self.tools.clone()
    }

    /// The configuration files that could not be read: their servers are missing.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Every declared server with its scope and state, by name.
    pub fn servers(&self) -> Vec<ServerInfo> {
        self.servers
            .values()
            .map(|server| ServerInfo {
                name: server.name().to_string(),
                scope: server.scope(),
                status: server.status(),
            })
            .collect()
    }

    pub fn status(&self, name: &str) -> Option<Status> {
        self.servers.get(name).map(|server| server.status())
    }

    /// What the system prompt tells the model about the deferred tools, or `None` without any.
    /// Only server names: the prompt is part of the cached prefix and must not change with the
    /// tools a server lists.
    pub fn note(&self) -> Option<String> {
        let names = self
            .servers
            .iter()
            .filter(|(_, server)| server.status() == Status::Connected)
            .filter(|(name, _)| self.tools.iter().any(|tool| tool.belongs_to(name)))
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
        if let Some(server) = self.servers.get(name) {
            server.stop();
        }
    }

    /// Closes every connection and waits for the server processes to exit.
    pub async fn shutdown(self) {
        self.servers.values().for_each(|server| server.stop());
        let supervisors = futures::future::join_all(self.supervisors);
        let _ = tokio::time::timeout(SHUTDOWN_GRACE, supervisors).await;
    }
}
