use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::{self, Choices, Declared, Paths, Scope};
use crate::connect::{Connected, connect};
use crate::output;
use crate::server::{Changes, Server, Supervisor};
use crate::tool::{McpTool, normalize};
use crate::transport::ServerTransport;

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
    pub(crate) fn from_env(env: &HashMap<String, String>) -> Self {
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

/// What a [`Manager`] knows, for whoever watches the servers connect: the tools that have
/// arrived, the state of every server, and a signal when either changes. Cheap to clone.
#[derive(Clone)]
pub struct Roster {
    servers: Arc<BTreeMap<String, Arc<Server>>>,
    /// The servers that were to connect at launch, sorted: what the system prompt names. It
    /// never changes with their state, so the cached prefix stays the same from one client and
    /// one resumption to the next.
    announced: Arc<[String]>,
    /// The tools that have arrived, in the order they did.
    arrived: Arc<Mutex<Arrivals>>,
    /// The servers that have not answered yet.
    pending: Arc<watch::Sender<usize>>,
    changes: Changes,
}

/// The servers of a session. Their tools are exposed as deferred [`McpTool`]s.
pub struct Manager {
    roster: Roster,
    supervisors: Vec<JoinHandle<()>>,
    warnings: Vec<String>,
}

impl Manager {
    /// Reads the configs, then connects every server in the background, each within
    /// `MCP_TIMEOUT`, and returns at once: the servers are [`Status::Connecting`], and their tools
    /// join the [`Roster`] as they answer. A server that fails is reported by [`Self::status`],
    /// not here; `Err` is an unreadable `--mcp-config`. Needs a Tokio runtime.
    pub fn launch(settings: Settings) -> Result<Self, String> {
        let config = config::load(
            &settings.paths,
            &settings.config,
            settings.strict,
            &settings.env,
        )?;
        let choices = Choices::load(&settings.paths);
        let limits = Limits::from_env(&settings.env);
        let delays: Arc<[Duration]> = settings.reconnect_delays.into();
        let changes = Changes::new();

        let mut servers = BTreeMap::new();
        let mut attempts = Vec::new();
        // The prefix `mcp__<server>__` that each server keeps, and the server that holds it. Only
        // a server that can connect holds one: a bad entry evicts nobody and keeps its own error.
        let mut prefixes = HashMap::<String, String>::new();
        for Declared {
            name,
            scope,
            transport,
        } in config.servers
        {
            let failed = |why: String| {
                Arc::new(Server::failed_at_start(
                    name.clone(),
                    scope,
                    changes.clone(),
                    why,
                ))
            };
            let prefix = normalize(&name);
            let server = match transport {
                _ if choices.keeps_off(&name, scope) => Arc::new(Server::disabled_at_start(
                    name.clone(),
                    scope,
                    changes.clone(),
                )),
                Err(error) => failed(error),
                Ok(_) if prefix.contains("__") || prefix.ends_with('_') => failed(format!(
                    "its name becomes `{prefix}` in the names of its tools, where `__` ends the \
                     name of the server: a name with `__` inside or `_` at its end could be \
                     read as another server and tool"
                )),
                Ok(_) if prefixes.contains_key(&prefix) => failed(format!(
                    "its name becomes `{prefix}` in the names of its tools, like the server \
                     `{}`, which is kept",
                    prefixes[&prefix]
                )),
                Ok(transport) => {
                    prefixes.insert(prefix, name.clone());
                    let server = Arc::new(Server::connecting(name.clone(), scope, changes.clone()));
                    attempts.push((server.clone(), transport));
                    server
                }
            };
            servers.insert(name, server);
        }
        let roster = Roster {
            announced: attempts
                .iter()
                .map(|(server, _)| server.name().to_owned())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
            servers: Arc::new(servers),
            arrived: Arc::default(),
            pending: Arc::new(watch::channel(attempts.len()).0),
            changes,
        };
        let supervisors = attempts
            .into_iter()
            .map(|(server, transport)| {
                let attempt = Attempt {
                    roster: roster.clone(),
                    server,
                    transport,
                    limits,
                    delays: delays.clone(),
                };
                tokio::spawn(attempt.run())
            })
            .collect();
        Ok(Self {
            roster,
            supervisors,
            warnings: config.warnings,
        })
    }

    /// [`Self::launch`], then waits until every server has answered or failed: the way for a
    /// client that has nothing to show meanwhile.
    pub async fn start(settings: Settings) -> Result<Self, String> {
        let manager = Self::launch(settings)?;
        manager.settled().await;
        Ok(manager)
    }

    /// What lets another task watch the servers while the manager stays with its owner.
    pub fn roster(&self) -> Roster {
        self.roster.clone()
    }

    /// Waits until no server is connecting any more.
    pub async fn settled(&self) {
        self.roster.settled().await;
    }

    /// The tools of the servers that connected, by name.
    pub fn tools(&self) -> Vec<McpTool> {
        self.roster.tools()
    }

    /// The configuration files that could not be read: their servers are missing.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Every declared server with its scope and state, by name.
    pub fn servers(&self) -> Vec<ServerInfo> {
        self.roster.servers()
    }

    pub fn status(&self, name: &str) -> Option<Status> {
        self.roster.status(name)
    }

    /// What the system prompt tells the model about the deferred tools, or `None` without any.
    pub fn note(&self) -> Option<String> {
        self.roster.note()
    }

    /// Cuts a server on purpose. It is not reconnected.
    pub fn disable(&self, name: &str) {
        if let Some(server) = self.roster.servers.get(name) {
            server.stop();
        }
    }

    /// Closes every connection, those still starting too, and waits for the server processes to
    /// exit.
    pub async fn shutdown(self) {
        self.roster
            .servers
            .values()
            .for_each(|server| server.stop());
        let supervisors = futures::future::join_all(self.supervisors);
        let _ = tokio::time::timeout(SHUTDOWN_GRACE, supervisors).await;
    }
}

impl Roster {
    /// The tools that have arrived, by name.
    pub fn tools(&self) -> Vec<McpTool> {
        let mut tools = self.arrived().tools.clone();
        tools.sort_by(|a, b| a.name().cmp(b.name()));
        tools
    }

    /// The tools that arrived after the first `seen` ones: what a watcher has not taken yet.
    pub fn tools_after(&self, seen: usize) -> Vec<McpTool> {
        self.arrived().tools.iter().skip(seen).cloned().collect()
    }

    /// The tools left out because another one has the same name: one line for each, naming both.
    pub fn clashes(&self) -> Vec<String> {
        self.arrived().clashes.clone()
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

    /// The server named `name` or, as Claude Code finds one, the server whose name is the same
    /// once normalized as in the names of its tools.
    pub(crate) fn server(&self, name: &str) -> Option<&Arc<Server>> {
        self.servers.get(name).or_else(|| {
            let wanted = normalize(name);
            self.servers
                .values()
                .find(|server| normalize(server.name()) == wanted)
        })
    }

    /// Every declared server, by name.
    pub(crate) fn each(&self) -> impl Iterator<Item = &Arc<Server>> {
        self.servers.values()
    }

    /// Whether a connected server has resources: what makes the resource tools worth offering.
    pub fn offers_resources(&self) -> bool {
        self.servers
            .values()
            .any(|server| server.offers_resources())
    }

    /// Whether a server is connecting, for the first time or again.
    pub fn connecting(&self) -> bool {
        self.servers
            .values()
            .any(|server| matches!(server.status(), Status::Connecting | Status::Reconnecting))
    }

    /// How many servers have not answered yet. Only goes down.
    pub fn pending(&self) -> usize {
        *self.pending.borrow()
    }

    /// Changes whenever a server or its tools do: the thing to wait on.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Waits until no server is connecting any more.
    pub async fn settled(&self) {
        let _ = self.pending.subscribe().wait_for(|left| *left == 0).await;
    }

    /// What the system prompt tells the model about the deferred tools, or `None` without any.
    /// Only the names of the servers declared at launch, sorted, in a fixed wording: the prompt
    /// is part of the cached prefix and must not change with the state of the connections nor
    /// with the tools a server lists.
    pub fn note(&self) -> Option<String> {
        if self.announced.is_empty() {
            return None;
        }
        Some(format!(
            "MCP servers are declared: {}. Their tools are deferred and appear once the servers \
             have answered: you load one with ToolSearch before calling it.",
            self.announced.join(", ")
        ))
    }

    /// The first answer of a server: it has connected or it has not, and it is not pending.
    fn answered(&self) {
        self.pending
            .send_modify(|left| *left = left.saturating_sub(1));
        self.changes.notify();
    }

    fn arrived(&self) -> MutexGuard<'_, Arrivals> {
        self.arrived.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The tools that have arrived. A name goes to one tool only: the model could not tell two apart,
/// and the API refuses the same name twice. Names that differ only by characters that
/// `mcp__<server>__<tool>` replaces (`a.b` and `a_b`) are the same name. Two servers never share
/// a name (see `Manager::launch`), so only the tools of one server can clash, and they arrive in
/// the order the server lists them.
#[derive(Default)]
struct Arrivals {
    tools: Vec<McpTool>,
    /// The tools left out, with the one that kept their name.
    clashes: Vec<String>,
}

impl Arrivals {
    /// Keeps the first tool of each name and notes the others.
    fn admit(&mut self, tools: impl IntoIterator<Item = McpTool>) {
        for tool in tools {
            match self.tools.iter().find(|kept| kept.name() == tool.name()) {
                Some(kept) => {
                    let clash = format!(
                        "MCP tool {} is left out: it is named {}, like {}, which is kept",
                        tool.origin(),
                        tool.name(),
                        kept.origin()
                    );
                    self.clashes.push(clash);
                }
                None => self.tools.push(tool),
            }
        }
    }
}

/// The first connection of one server, then the watch over it.
struct Attempt {
    roster: Roster,
    server: Arc<Server>,
    transport: Box<dyn ServerTransport>,
    limits: Limits,
    delays: Arc<[Duration]>,
}

impl Attempt {
    /// A server cut meanwhile stops the attempt; its process goes with the dropped future.
    async fn run(self) {
        let Self {
            roster,
            server,
            transport,
            limits,
            delays,
        } = self;
        let attempt = tokio::select! {
            result = connect(server.name(), &*transport, limits.startup_timeout) => result,
            () = server.stopped() => Err("the server was cut while it connected".into()),
        };
        match attempt {
            Ok(Connected { client, tools }) => {
                if !server.connected(&client) {
                    roster.answered();
                    return;
                }
                // The tools are in before the server counts as answered: whoever sees the server
                // answered finds them.
                let arrived = tools.iter().map(|tool| McpTool::new(&server, limits, tool));
                roster.arrived().admit(arrived);
                roster.answered();
                Supervisor::new(server, transport, limits.startup_timeout, delays)
                    .run(client)
                    .await;
            }
            Err(error) => {
                server.failed(error);
                roster.answered();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Changes;

    fn tool(server: &Arc<Server>, name: &str) -> McpTool {
        let tool = rmcp::model::Tool::new(name.to_owned(), "", Arc::new(Default::default()));
        let limits = Limits::from_env(&HashMap::new());
        McpTool::new(server, limits, &tool)
    }

    #[test]
    fn the_first_tool_of_a_name_is_kept_and_the_others_are_named_in_a_clash() {
        let server = |name: &str| {
            Arc::new(Server::connecting(
                name.into(),
                Scope::Project,
                Changes::new(),
            ))
        };
        let (docs, wiki) = (server("docs"), server("wiki"));
        let mut arrivals = Arrivals::default();

        arrivals.admit([tool(&docs, "a.b"), tool(&docs, "a_b"), tool(&docs, "other")]);
        arrivals.admit([tool(&wiki, "a.b")]);

        let names = arrivals.tools.iter().map(McpTool::name).collect::<Vec<_>>();
        assert_eq!(
            names,
            ["mcp__docs__a_b", "mcp__docs__other", "mcp__wiki__a_b"]
        );
        assert_eq!(
            arrivals.clashes,
            [
                "MCP tool `a_b` of server `docs` is left out: it is named mcp__docs__a_b, like \
              `a.b` of server `docs`, which is kept"
            ]
        );
    }
}
