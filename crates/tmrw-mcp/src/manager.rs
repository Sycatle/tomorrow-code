use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::cache::{ListingCache, Remembered};
use crate::config::{self, Choices, ConfigError, Declared, Paths, Scope};
use crate::connect::{Failure, connect};
use crate::elicit::ElicitationHooks;
use crate::handler::{Handler, Roots, Sink};
use crate::oauth::{Browser, SignIn, SystemBrowser, incomplete, unsupported};
use crate::output;
use crate::resources::ReadMcpResource;
use crate::server::{Changes, Server, Supervisor};
use crate::skills::SkillSink;
use crate::tool::{Jobs, McpTool, normalize};
use crate::transport::ServerTransport;

pub use crate::server::Status;

const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// What `/mcp` waits beyond `MCP_TIMEOUT` for a server it connects to answer.
const SETTLE_MARGIN: Duration = Duration::from_secs(1);

pub struct Settings {
    pub paths: Paths,
    /// `--mcp-config` values: files or inline JSON.
    pub config: Vec<String>,
    /// `--strict-mcp-config`: only `config` is used.
    pub strict: bool,
    /// The servers of the enabled plugins, named `plugin:<plugin>:<server>`, with the plugin's
    /// variables in place.
    pub plugins: serde_json::Map<String, serde_json::Value>,
    /// The environment: `${VAR}` in configs, `MCP_TIMEOUT`, `MCP_TOOL_TIMEOUT`, `MAX_MCP_OUTPUT_TOKENS`.
    pub env: HashMap<String, String>,
    /// How long to wait before each attempt to bring back a server that went down: 1 s, 2 s,
    /// 5 s, 10 s, then 30 s, ten attempts, each at most `TMRW_MCP_RESTART_MAX_DELAY_MS`.
    pub reconnect_delays: Vec<Duration>,
    /// Where a sign-in sends the user to authorize.
    pub browser: Arc<dyn Browser>,
    /// What runs the `Elicitation` and `ElicitationResult` hooks of the session.
    pub elicitation_hooks: Option<Arc<dyn ElicitationHooks>>,
    /// What the servers read with `roots/list`: the working directory unless set.
    pub roots: Roots,
    /// A stdio server whose tools are known from its last connection starts on first use, as in
    /// a session; off, every server connects at launch, as `mcp list` checks them.
    pub connect_on_use: bool,
    /// The `.mcp.json` servers that stay off: the person did not trust the folder that brings
    /// them.
    pub withheld: std::collections::BTreeSet<String>,
    /// The servers, whatever their scope, that this session does not use: Code Mode leaves out
    /// those of Claude in Chrome and computer use.
    pub unused: std::collections::BTreeSet<String>,
    /// The servers `--channels` lets push messages into the session.
    pub channels: crate::Channels,
    /// The servers the SDK client hosts, named in its `initialize`.
    pub sdk: Option<crate::SdkServers>,
}

impl Settings {
    pub fn new(cwd: PathBuf, env: HashMap<String, String>) -> Self {
        let ceiling = env
            .get("TMRW_MCP_RESTART_MAX_DELAY_MS")
            .and_then(|ms| ms.parse().ok())
            .map_or(Duration::MAX, Duration::from_millis);
        let reconnect_delays = [1, 2, 5, 10, 30, 30, 30, 30, 30, 30]
            .into_iter()
            .map(|secs| Duration::from_secs(secs).min(ceiling))
            .collect();
        Self {
            paths: Paths::from_env(cwd.clone(), &env),
            config: Vec::new(),
            strict: false,
            plugins: serde_json::Map::new(),
            env,
            reconnect_delays,
            roots: Roots::new(vec![cwd.clone()]),
            connect_on_use: false,
            browser: Arc::new(SystemBrowser),
            elicitation_hooks: None,
            withheld: std::collections::BTreeSet::new(),
            unused: std::collections::BTreeSet::new(),
            channels: crate::Channels::default(),
            sdk: None,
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
    /// The tasks extension is declared: a server may run a call as a task. Off with
    /// `CLAUDE_CODE_DISABLE_MCP_TASKS=1`.
    pub(crate) tasks: bool,
    /// A call the server runs as a task moves to the background; with
    /// `CLAUDE_CODE_DISABLE_MCP_TASK_BACKGROUND`, the call waits for it.
    pub(crate) task_background: bool,
    /// `CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS`: a call still running after this moves to the
    /// background.
    pub(crate) auto_background: Option<Duration>,
}

impl Limits {
    pub(crate) fn from_env(env: &HashMap<String, String>) -> Self {
        let number = |key: &str| env.get(key).and_then(|value| value.parse::<u64>().ok());
        let set = |key: &str| {
            env.get(key).is_some_and(|value| {
                matches!(
                    value.trim().to_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            })
        };
        Self {
            startup_timeout: number("MCP_TIMEOUT")
                .map_or(DEFAULT_STARTUP_TIMEOUT, Duration::from_millis),
            tool_timeout: number("MCP_TOOL_TIMEOUT").map(Duration::from_millis),
            max_tokens: number("MAX_MCP_OUTPUT_TOKENS")
                .map_or(output::DEFAULT_MAX_TOKENS, |tokens| tokens as usize),
            tasks: !set("CLAUDE_CODE_DISABLE_MCP_TASKS"),
            task_background: !set("CLAUDE_CODE_DISABLE_MCP_TASK_BACKGROUND"),
            auto_background: number("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS")
                .filter(|ms| *ms > 0)
                .map(Duration::from_millis),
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
    servers: Arc<Servers>,
    /// The servers that were to connect at launch, sorted: what the system prompt names. It
    /// never changes with their state, so the cached prefix stays the same from one client and
    /// one resumption to the next.
    announced: Arc<[String]>,
    /// The tools that have arrived, in the order they did.
    arrived: Arc<Mutex<Arrivals>>,
    /// The servers that have not answered yet.
    pending: Arc<watch::Sender<usize>>,
    changes: Changes,
    /// The `--mcp-config` entries that failed validation.
    rejected: Arc<[ConfigError]>,
    /// Where a call that moves to the background runs, once the host gave it.
    jobs: Jobs,
    /// Where the skills the servers serve go, once the host gave the session's.
    skills: SkillSink,
}

/// What `mcp_set_servers` did: the servers added (or whose entry changed), those removed, and
/// why the others could not be.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Managed {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub errors: BTreeMap<String, String>,
}

/// The declared servers by name; the SDK client may add and remove some while the session runs.
#[derive(Default)]
pub(crate) struct Servers(std::sync::RwLock<BTreeMap<String, Arc<Server>>>);

impl Servers {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<String, Arc<Server>>> {
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<String, Arc<Server>>> {
        self.0.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, name: &str) -> Option<Arc<Server>> {
        self.read().get(name).cloned()
    }

    fn values(&self) -> Vec<Arc<Server>> {
        self.read().values().cloned().collect()
    }
}

/// The servers of a session. Their tools are exposed as deferred [`McpTool`]s.
pub struct Manager {
    control: Control,
    warnings: Vec<String>,
    /// Tells the connected servers that the roots changed.
    roots_watch: JoinHandle<()>,
}

/// What a server is joined with: its transport, or why its entry cannot be used.
type Entry = Result<Arc<dyn ServerTransport>, String>;

/// Starts, restarts and stops the connections of the servers, as `/mcp` asks: one task per
/// server, which a new start replaces. Cheap to clone.
#[derive(Clone)]
pub struct Control {
    inner: Arc<Connections>,
}

struct Connections {
    roster: Roster,
    entries: Mutex<HashMap<String, Entry>>,
    /// The SDK client's servers (`mcp_set_servers`): those it manages now, and every one it
    /// ever did, which stays declared once cut so that its tools stay withdrawn.
    managed: Mutex<(BTreeSet<String>, BTreeSet<String>)>,
    /// The SDK client that hosts the servers of type `sdk`.
    sdk: Option<Arc<dyn crate::SdkHost>>,
    tasks: Mutex<HashMap<String, JoinHandle<()>>>,
    limits: Limits,
    delays: Arc<[Duration]>,
    /// Where `/mcp disable` and `/mcp enable` keep the choice.
    paths: Paths,
    /// Where `/mcp login` sends the user to authorize.
    browser: Arc<dyn Browser>,
    elicitation_hooks: Option<Arc<dyn ElicitationHooks>>,
    roots: Roots,
    channels: crate::Channels,
    /// Where what the servers list is kept for the next sessions.
    listings: Option<ListingCache>,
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
            &settings.plugins,
            &settings.env,
        )?;
        let mut config = config;
        config.host_sdk_servers(settings.sdk.as_ref());
        let sdk_names: BTreeSet<String> = settings
            .sdk
            .iter()
            .flat_map(|sdk| sdk.names.iter().cloned())
            .collect();
        let choices = Choices::load(&settings.paths);
        let changes = Changes::new();
        let listings = ListingCache::from_env(&settings.env);
        let mut cached = Vec::new();

        let mut servers = BTreeMap::new();
        let mut entries = HashMap::new();
        let mut first = Vec::new();
        // The prefix `mcp__<server>__` that each server keeps, and the server that holds it. Only
        // a server that can connect holds one: a bad entry evicts nobody and keeps its own error.
        let mut prefixes = HashMap::<String, String>::new();
        for Declared {
            name,
            scope,
            transport,
            options,
        } in config.servers
        {
            let prefix = normalize(&name);
            let entry: Entry = match transport {
                Err(error) => Err(error),
                Ok(_) if prefix.contains("__") || prefix.ends_with('_') => Err(format!(
                    "its name becomes `{prefix}` in the names of its tools, where `__` ends the \
                     name of the server: a name with `__` inside or `_` at its end could be \
                     read as another server and tool"
                )),
                Ok(_) if prefixes.contains_key(&prefix) => Err(format!(
                    "its name becomes `{prefix}` in the names of its tools, like the server \
                     `{}`, which is kept",
                    prefixes[&prefix]
                )),
                Ok(transport) => {
                    prefixes.insert(prefix, name.clone());
                    Ok(Arc::from(transport))
                }
            };
            let withheld = scope == Scope::Project && settings.withheld.contains(&name)
                || settings.unused.contains(&name);
            let server = if withheld || choices.keeps_off(&name, scope) {
                Server::disabled_at_start(name.clone(), scope, changes.clone())
            } else if let Err(why) = &entry {
                Server::failed_at_start(name.clone(), scope, changes.clone(), why.clone())
            } else if let Some(listing) = entry
                .as_ref()
                .ok()
                .filter(|_| settings.connect_on_use)
                .and_then(|transport| listings.as_ref()?.get(&name, &transport.fingerprint()?))
            {
                let resources = listing.resources;
                cached.push((name.clone(), listing));
                Server::cached(name.clone(), scope, changes.clone(), resources)
            } else {
                first.push(name.clone());
                Server::connecting(name.clone(), scope, changes.clone())
            };
            servers.insert(name.clone(), Arc::new(server.with_options(options)));
            entries.insert(name, entry);
        }
        if !servers.contains_key(crate::ide::SERVER) {
            servers.insert(
                crate::ide::SERVER.to_owned(),
                Arc::new(Server::disabled_at_start(
                    crate::ide::SERVER.to_owned(),
                    Scope::Dynamic,
                    changes.clone(),
                )),
            );
        }
        let pending = first.len();
        // A cached server is announced as the others: the prompt stays the same whether it
        // starts at launch or on first use.
        let mut announced = first
            .iter()
            .chain(cached.iter().map(|(name, _)| name))
            .cloned()
            .collect::<Vec<_>>();
        announced.sort();
        let roster = Roster {
            pending: Arc::new(watch::channel(pending).0),
            announced: announced.into(),
            servers: Arc::new(Servers(std::sync::RwLock::new(servers))),
            arrived: Arc::default(),
            changes,
            rejected: config.errors.into(),
            jobs: Jobs::default(),
            skills: SkillSink::default(),
        };
        let control = Control {
            inner: Arc::new(Connections {
                roster,
                entries: Mutex::new(entries),
                managed: Mutex::new((sdk_names.clone(), sdk_names)),
                sdk: settings.sdk.as_ref().map(|sdk| sdk.host.clone()),
                tasks: Mutex::default(),
                limits: Limits::from_env(&settings.env),
                delays: settings.reconnect_delays.into(),
                paths: settings.paths,
                browser: settings.browser,
                elicitation_hooks: settings.elicitation_hooks,
                roots: settings.roots.clone(),
                channels: settings.channels.clone(),
                listings,
            }),
        };
        let limits = control.inner.limits;
        for (name, listing) in &cached {
            if let Some(server) = control.inner.roster.servers.get(name) {
                control.inner.roster.admit(&server, limits, &listing.tools);
                server.set_prompts(listing.prompts.clone());
            }
            control.spawn(name, false);
        }
        for name in &first {
            control.spawn(name, true);
        }
        let roots_watch =
            tokio::spawn(announce_roots(settings.roots, control.inner.roster.clone()));
        Ok(Self {
            control,
            warnings: config.warnings,
            roots_watch,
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
        self.control.inner.roster.clone()
    }

    /// What lets `/mcp` reconnect, enable and disable the servers.
    pub fn control(&self) -> Control {
        self.control.clone()
    }

    /// Waits until no server is connecting any more.
    pub async fn settled(&self) {
        self.control.inner.roster.settled().await;
    }

    /// The tools of the servers that connected, by name.
    pub fn tools(&self) -> Vec<McpTool> {
        self.control.inner.roster.tools()
    }

    /// The configuration files that could not be read: their servers are missing.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Every declared server with its scope and state, by name.
    pub fn servers(&self) -> Vec<ServerInfo> {
        self.control.inner.roster.servers()
    }

    pub fn status(&self, name: &str) -> Option<Status> {
        self.control.inner.roster.status(name)
    }

    /// What the system prompt tells the model about the deferred tools, or `None` without any.
    pub fn note(&self) -> Option<String> {
        self.control.inner.roster.note()
    }

    /// Cuts a server for this session only. It is not reconnected.
    pub fn disable(&self, name: &str) {
        if let Some(server) = self.control.inner.roster.servers.get(name) {
            server.stop();
        }
    }

    /// Closes every connection, those still starting too, and waits for the server processes to
    /// exit.
    pub async fn shutdown(self) {
        let inner = &self.control.inner;
        inner
            .roster
            .servers
            .values()
            .iter()
            .for_each(|server| server.stop());
        let tasks = std::mem::take(&mut *inner.tasks());
        let tasks = futures::future::join_all(tasks.into_values());
        let _ = tokio::time::timeout(SHUTDOWN_GRACE, tasks).await;
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.roots_watch.abort();
    }
}

/// Sends `notifications/roots/list_changed` to every connected server each time the roots
/// change. A server that connects later reads them as they are.
async fn announce_roots(roots: Roots, roster: Roster) {
    let mut changes = roots.changes();
    while changes.changed().await.is_ok() {
        let peers = roster
            .each()
            .filter_map(|server| server.peer().ok())
            .collect::<Vec<_>>();
        futures::future::join_all(peers.iter().map(|peer| peer.notify_roots_list_changed())).await;
    }
}

impl Control {
    pub(crate) fn paths(&self) -> &Paths {
        &self.inner.paths
    }

    /// Every declared server with its scope and state, by name.
    pub fn servers(&self) -> Vec<ServerInfo> {
        self.inner.roster.servers()
    }

    pub fn status(&self, name: &str) -> Option<Status> {
        self.inner.roster.status(name)
    }

    /// Signs in to a remote server, then connects it again; returns how that went. `show` gets
    /// the address to authorize at.
    pub async fn login(
        &self,
        name: &str,
        show: &mut (dyn FnMut(String) + Send),
    ) -> Result<Status, String> {
        let transport = match self.inner.entry(name) {
            Some(Ok(transport)) => transport,
            _ => return Err(unsupported(name)),
        };
        let remote = transport.remote().ok_or_else(|| unsupported(name))?;
        SignIn::of(name, remote)?
            .run(Some(&*self.inner.browser), show)
            .await
            .map_err(|error| incomplete(name, &error))?;
        Ok(self.reconnect(name).await.unwrap_or(Status::Disabled))
    }

    /// The resource `uri` of `server`, as `ReadMcpResourceTool` gives it, for a prompt that
    /// mentions `@server:uri`. `None` when no server has that name.
    pub async fn read_resource(&self, server: &str, uri: &str) -> Option<Result<String, String>> {
        self.inner.roster.server(server)?;
        Some(
            ReadMcpResource::new(self.inner.roster.clone())
                .read_uri(server, uri)
                .await,
        )
    }

    /// The resources of the connected servers that a prompt may mention (`@server:uri`), with
    /// their names.
    pub async fn mentionable_resources(&self) -> Vec<(String, String)> {
        crate::resources::mentionable(&self.inner.roster).await
    }

    /// The resource templates of the connected servers, with their names.
    pub async fn mentionable_templates(&self) -> Vec<(String, String)> {
        crate::resources::mentionable_templates(&self.inner.roster).await
    }

    /// The prompts of the servers, which the user runs as commands.
    pub fn roster(&self) -> Roster {
        self.inner.roster.clone()
    }

    /// How many tools of the server have arrived.
    pub fn tool_count(&self, name: &str) -> usize {
        self.inner.roster.arrived().count_of(name)
    }

    /// The transport of the server, `stdio`, `http` or `sse`, when its entry is usable.
    pub fn kind(&self, name: &str) -> Option<&'static str> {
        match self.inner.entry(name)? {
            Ok(transport) => Some(transport.kind()),
            Err(_) => None,
        }
    }

    /// Closes the connection of a server that is not disabled and connects it again; returns how
    /// that went. `None` for a server that is not declared.
    pub async fn reconnect(&self, name: &str) -> Option<Status> {
        let server = self.inner.roster.servers.get(name)?;
        self.abort(name);
        if server.restart() {
            self.spawn(name, false);
        }
        Some(self.settle(&server).await)
    }

    /// `mcp_set_servers` of the SDK client: the servers it manages become `servers` (name to
    /// entry, `{"type": "sdk"}` for one it hosts). Those it no longer names are cut; the new
    /// ones and those whose entry changed start connecting, without waiting: the SDK client's
    /// own servers answer through the channel this answer goes on. `mcp_status` tells how it went.
    pub fn set_managed(&self, servers: &serde_json::Map<String, serde_json::Value>) -> Managed {
        let inner = &self.inner;
        let mut result = Managed::default();
        let (current, ever) = inner
            .managed
            .lock()
            .map(|managed| managed.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone());
        for name in current.iter().filter(|name| !servers.contains_key(*name)) {
            if let Some(server) = inner.roster.servers.get(name) {
                server.stop();
            }
            self.abort(name);
            result.removed.push(name.clone());
        }
        for (name, raw) in servers {
            let transport = match crate::transport::parse(raw) {
                Ok(transport) if transport.kind() == "sdk" => {
                    Box::new(crate::sdk::SdkServer::new(name.clone(), inner.sdk.clone()))
                }
                Ok(transport) => transport,
                Err(error) => {
                    result.errors.insert(name.clone(), error);
                    continue;
                }
            };
            let existing = inner.roster.servers.get(name);
            if existing.is_some() && !ever.contains(name) {
                result.errors.insert(
                    name.clone(),
                    "a server of this name is already declared".into(),
                );
                continue;
            }
            let prefix = normalize(name);
            if prefix.contains("__") || prefix.ends_with('_') {
                result.errors.insert(
                    name.clone(),
                    format!("its name becomes `{prefix}` in the names of its tools"),
                );
                continue;
            }
            let unchanged = current.contains(name)
                && inner
                    .entry(name)
                    .and_then(Result::ok)
                    .map(|old| old.to_json())
                    == Some(transport.to_json());
            if unchanged {
                continue;
            }
            inner
                .entries
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(name.clone(), Ok(Arc::from(transport)));
            match existing {
                Some(server) => {
                    self.abort(name);
                    let _ = server.enable() || server.restart();
                }
                None => {
                    let server = Server::connecting(
                        name.clone(),
                        Scope::Dynamic,
                        inner.roster.changes.clone(),
                    );
                    inner
                        .roster
                        .servers
                        .write()
                        .insert(name.clone(), Arc::new(server));
                }
            }
            self.spawn(name, false);
            result.added.push(name.clone());
        }
        let now: BTreeSet<String> = servers
            .keys()
            .filter(|name| !result.errors.contains_key(*name))
            .cloned()
            .collect();
        let mut managed = inner.managed.lock().unwrap_or_else(PoisonError::into_inner);
        managed.1.extend(now.iter().cloned());
        managed.0 = now;
        result
    }

    /// Joins the IDE as the server `ide`, for this session: declares it, connects it, and
    /// returns how that went.
    ///
    /// # Errors
    /// The lock of the IDE does not make a usable entry.
    pub async fn join_ide(&self, ide: &crate::Ide) -> Result<Status, String> {
        let name = crate::ide::SERVER;
        let transport = crate::transport::parse(&ide.entry())?;
        let server = self
            .inner
            .roster
            .servers
            .get(name)
            .ok_or_else(|| "the IDE server is not available in this session".to_owned())?;
        self.inner
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(name.to_owned(), Ok(Arc::from(transport)));
        self.abort(name);
        if server.enable() || server.restart() {
            self.spawn(name, false);
        }
        Ok(self.settle(&server).await)
    }

    /// Brings a disabled server back and connects it, for this session and the next ones of the
    /// project. `Err` when the choice cannot be saved.
    pub async fn enable(&self, name: &str) -> Result<Option<Status>, String> {
        let Some(server) = self.inner.roster.servers.get(name) else {
            return Ok(None);
        };
        config::keep_off(&self.inner.paths, name, false)?;
        if server.enable() {
            self.spawn(name, false);
        }
        Ok(Some(self.settle(&server).await))
    }

    /// Cuts a server, for this session and the next ones of the project. `Ok(false)` for a
    /// server that is not declared; `Err` when the choice cannot be saved.
    pub fn disable(&self, name: &str) -> Result<bool, String> {
        let Some(server) = self.inner.roster.servers.get(name) else {
            return Ok(false);
        };
        config::keep_off(&self.inner.paths, name, true)?;
        server.stop();
        self.abort(name);
        Ok(true)
    }

    /// Starts the connection of a server, in place of the one it had. An entry that cannot be
    /// used fails the server at once.
    fn spawn(&self, name: &str, first: bool) {
        let inner = &self.inner;
        let Some(server) = inner.roster.servers.get(name) else {
            return;
        };
        let transport = match inner.entry(name) {
            Some(Ok(transport)) => transport,
            Some(Err(why)) => return server.failed(why),
            None => return,
        };
        let remembered = inner
            .listings
            .clone()
            .zip(transport.fingerprint())
            .map(|(cache, fingerprint)| Remembered::new(cache, fingerprint));
        let attempt = Attempt {
            tools: Arc::new(Sink::new(
                inner.roster.clone(),
                server.clone(),
                inner.limits,
                remembered,
                inner.browser.clone(),
                inner.elicitation_hooks.clone(),
                inner.channels.clone(),
            )),
            roots: inner.roots.clone(),
            server,
            transport,
            limits: inner.limits,
            delays: inner.delays.clone(),
            pending: Pending {
                roster: first.then(|| inner.roster.clone()),
            },
        };
        if let Some(previous) = inner
            .tasks()
            .insert(name.to_owned(), tokio::spawn(attempt.run()))
        {
            previous.abort();
        }
    }

    fn abort(&self, name: &str) {
        if let Some(task) = self.inner.tasks().remove(name) {
            task.abort();
        }
    }

    /// Waits until the server is no longer connecting, `MCP_TIMEOUT` at most.
    async fn settle(&self, server: &Server) -> Status {
        let mut changes = self.inner.roster.changes();
        let settled = async {
            loop {
                let status = server.status();
                if !matches!(status, Status::Connecting) || changes.changed().await.is_err() {
                    return status;
                }
            }
        };
        let limit = self.inner.limits.startup_timeout + SETTLE_MARGIN;
        tokio::time::timeout(limit, settled)
            .await
            .unwrap_or_else(|_| server.status())
    }
}

impl Connections {
    fn entry(&self, name: &str) -> Option<Entry> {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
            .cloned()
    }

    fn tasks(&self) -> MutexGuard<'_, HashMap<String, JoinHandle<()>>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Roster {
    /// The tools that have arrived, by name.
    pub fn tools(&self) -> Vec<McpTool> {
        let mut tools = self.arrived().tools.clone();
        tools.sort_by(|a, b| a.name().cmp(b.name()));
        tools
    }

    /// Calls `tool` of `server` by the names the server knows, outside the permissions: what an
    /// `mcp_tool` hook does. A server still connecting is waited for.
    ///
    /// # Errors
    /// The server is not connected, has no such tool, or the tool answered an error.
    pub async fn call_hook_tool(
        &self,
        server: &str,
        tool: &str,
        input: serde_json::Value,
    ) -> Result<String, String> {
        let Some(found) = self.server(server) else {
            return Err(format!("MCP server '{server}' not connected"));
        };
        let find = || {
            self.arrived()
                .tools
                .iter()
                .find(|known| known.belongs_to(&found) && known.original() == tool)
                .cloned()
        };
        let mut known = find();
        if known.is_none()
            && matches!(
                found.status(),
                Status::Connecting | Status::Reconnecting { .. } | Status::Cached
            )
        {
            self.settled().await;
            known = find();
        }
        match (known, found.status()) {
            (Some(known), _) => tmrw_tools::Tool::call(&known, input).await,
            (None, Status::Connected) => Err(format!(
                "MCP tool \"{tool}\" not found on server \"{server}\""
            )),
            (None, _) => Err(format!("MCP server '{server}' not connected")),
        }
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
        self.each()
            .filter(|server| {
                server.name() != crate::ide::SERVER || server.status() != Status::Disabled
            })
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
    pub(crate) fn server(&self, name: &str) -> Option<Arc<Server>> {
        self.servers.get(name).or_else(|| {
            let wanted = normalize(name);
            self.each()
                .find(|server| normalize(server.name()) == wanted)
        })
    }

    /// Every declared server, by name.
    pub(crate) fn each(&self) -> std::vec::IntoIter<Arc<Server>> {
        self.servers.values().into_iter()
    }

    /// Where a call that moves to the background (a call the server runs as a task) runs and
    /// reports: the session's background commands, which `TaskStop` ends.
    pub fn run_background_in(&self, shells: Arc<tmrw_tools::Shells>) {
        let _ = self.jobs.set(shells);
    }

    /// Where the skills the servers serve join, as `server:skill`. The servers connected already
    /// are asked for theirs.
    pub fn serve_skills_to(&self, skills: tmrw_tools::Skills) {
        if self.skills.set(skills).is_err() {
            return;
        }
        for server in self.each() {
            if let Ok(peer) = server.peer() {
                let (sink, name) = (self.skills.clone(), server.name().to_owned());
                tokio::spawn(async move { crate::skills::serve(&sink, &name, &peer).await });
            }
        }
    }

    /// The skills of `server`, listed again: on connecting.
    pub(crate) fn relist_skills(
        &self,
        server: &Server,
        peer: rmcp::service::Peer<rmcp::RoleClient>,
    ) {
        if self.skills.get().is_none() {
            return;
        }
        let (sink, name) = (self.skills.clone(), server.name().to_owned());
        tokio::spawn(async move { crate::skills::serve(&sink, &name, &peer).await });
    }

    /// The `--mcp-config` entries that failed validation: Claude Code's `mcp_server_errors`.
    pub fn config_errors(&self) -> &[ConfigError] {
        &self.rejected
    }

    /// The name prefixes (`mcp__x__`) of the tools of the servers that went away: failed, cut,
    /// or waiting for a sign-in. Their tools are no longer offered.
    pub fn withdrawn(&self) -> Vec<String> {
        self.each()
            .filter(|server| {
                matches!(
                    server.status(),
                    Status::Failed(_) | Status::Disabled | Status::NeedsAuth
                )
            })
            .map(|server| format!("mcp__{}__", normalize(server.name())))
            .collect()
    }

    /// Whether a connected server has resources: what makes the resource tools worth offering.
    pub fn offers_resources(&self) -> bool {
        self.each().any(|server| server.offers_resources())
    }

    /// Whether a connected server lists directories: what makes `ReadMcpResourceDirTool` worth
    /// offering.
    pub fn offers_directory_read(&self) -> bool {
        self.each().any(|server| server.offers_directory_read())
    }

    /// Whether a server is connecting, for the first time or again.
    pub fn connecting(&self) -> bool {
        self.each().any(|server| {
            matches!(
                server.status(),
                Status::Connecting | Status::Reconnecting { .. }
            )
        })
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

    /// The tools a server lists join the others, then whoever watches hears of it.
    pub(crate) fn admit(&self, server: &Arc<Server>, limits: Limits, tools: &[rmcp::model::Tool]) {
        // `tools` and `toolPermissions: blocked` of the entry leave tools out, as in Claude Code.
        let options = server.options();
        let limits = options.limits(limits);
        let arrived = tools
            .iter()
            .filter(|tool| options.exposes(&tool.name))
            .map(|tool| McpTool::new(server, limits, tool, self.jobs.clone()));
        self.arrived().admit(arrived);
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
                // The same tool, back with its server.
                Some(kept) if kept.same_as(&tool) => {}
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

impl Arrivals {
    fn count_of(&self, server: &str) -> usize {
        self.tools
            .iter()
            .filter(|tool| tool.server_name() == server)
            .count()
    }
}

/// The answer a first connection owes to the servers still pending: given once, when the server
/// has answered, or when the attempt is dropped (a server cut, a task aborted) before it did.
struct Pending {
    roster: Option<Roster>,
}

impl Pending {
    fn answer(&mut self) {
        if let Some(roster) = self.roster.take() {
            roster.answered();
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.answer();
    }
}

/// One connection of one server, then the watch over it.
struct Attempt {
    roots: Roots,
    tools: Arc<Sink>,
    server: Arc<Server>,
    transport: Arc<dyn ServerTransport>,
    limits: Limits,
    delays: Arc<[Duration]>,
    /// What the connection at launch owes to the servers still pending; nothing for a later one.
    pending: Pending,
}

impl Attempt {
    /// A server cut meanwhile stops the attempt; its process goes with the dropped future.
    async fn run(self) {
        let Self {
            roots,
            tools: sink,
            server,
            transport,
            limits,
            delays,
            mut pending,
        } = self;
        let mut answered = || pending.answer();
        tokio::select! {
            () = server.wanted() => {}
            () = server.stopped() => return,
        }
        let handler = Handler::session(roots.clone(), sink.clone());
        let attempt = tokio::select! {
            result = connect(server.name(), &*transport, handler, limits.startup_timeout) => result,
            () = server.stopped() => Err(Failure::Failed("the server was cut while it connected".into())),
        };
        match attempt {
            Ok(connected) => {
                if !server.connected(&connected.client) {
                    answered();
                    return;
                }
                // The tools are in before the server counts as answered: whoever sees the server
                // answered finds them.
                sink.admit(&connected);
                answered();
                Supervisor::new(
                    server,
                    transport,
                    limits.startup_timeout,
                    delays,
                    roots,
                    sink,
                )
                .run(connected.client)
                .await;
            }
            Err(failure) => {
                server.refused(failure);
                answered();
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
        McpTool::new(server, limits, &tool, Jobs::default())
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
