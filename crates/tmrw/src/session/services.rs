//! What a session runs beside the core: the MCP servers, the background commands and the deferred
//! tools the servers bring.

use std::sync::Arc;

use tmrw_mcp::{
    Control, ListMcpResources, Manager, ReadMcpResource, ReadMcpResourceDir, Roster, Settings,
    Status, WaitForMcpServers,
};
use tmrw_tools::{Background, DeferredTools, Shells, SubagentLimits, Tool};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::permissions::{Guard, Guarded};

/// Whether the session waits for its MCP servers before it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    /// Until every server has answered or failed: the tools of the servers are there when the
    /// core starts, and the system prompt says so.
    Settled,
    /// No wait: the servers connect in the background and their tools join the session as they
    /// answer.
    Immediate,
}

/// How the servers are doing, for a client that shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// The servers being connected.
    pub connecting: Vec<String>,
    /// The servers that went down and are being brought back, with the attempt.
    pub restarting: Vec<(String, usize)>,
    /// The servers that are not connected and will not be, with why.
    pub failed: Vec<(String, String)>,
    /// The tools left out because another one has their name.
    pub clashes: Vec<String>,
}

impl Progress {
    fn of(roster: &Roster) -> Self {
        let mut progress = Self {
            clashes: roster.clashes(),
            ..Self::default()
        };
        for server in roster.servers() {
            let name = server.name;
            match server.status {
                Status::Connecting => progress.connecting.push(name),
                Status::Reconnecting { attempt, .. } => progress.restarting.push((name, attempt)),
                Status::Failed(why) => progress.failed.push((name, why)),
                Status::NeedsAuth => progress.failed.push((
                    name.clone(),
                    format!("needs authentication: run `/mcp login {name}`"),
                )),
                Status::Connected | Status::Cached | Status::Disabled => {}
            }
        }
        progress
    }

    /// One line per server that failed and per tool left out, as a warning.
    pub fn problems(&self) -> Vec<String> {
        self.failed
            .iter()
            .map(|(name, why)| format!("MCP server {name} failed to connect: {why}"))
            .chain(self.clashes.iter().cloned())
            .collect()
    }
}

/// The services of a session. [`Services::shutdown`] ends them.
pub struct Services {
    mcp: Manager,
    shells: Arc<Shells>,
    background: Arc<Background>,
    deferred: DeferredTools,
    pump: JoinHandle<()>,
    progress: watch::Receiver<Progress>,
    /// Kills the background commands under memory pressure while the session is idle.
    reaper: Option<JoinHandle<()>>,
}

impl Services {
    /// Starts the MCP servers and the background commands. The tools of the servers are wrapped
    /// in `guard` as the others are. `subagents` is how many subagents run at once. Needs a
    /// Tokio runtime.
    ///
    /// # Errors
    /// An unreadable `--mcp-config`. A server that fails to connect is not an error: it shows in
    /// [`Self::progress`].
    pub async fn start(
        settings: Settings,
        guard: &Guard,
        startup: Startup,
        subagents: SubagentLimits,
    ) -> Result<(Self, Vec<String>), String> {
        let upfront = settings
            .env
            .get("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH")
            .and_then(|chars| chars.trim().parse::<usize>().ok());
        let mcp = Manager::launch(settings)?;
        let warnings = mcp.warnings().to_vec();
        let roster = mcp.roster();
        let deferred =
            upfront.map_or_else(DeferredTools::default, DeferredTools::with_upfront_limit);
        deferred.expect(roster.pending());
        let (sender, progress) = watch::channel(Progress::of(&roster));
        // Deferred as in Claude Code, once a server that has resources connects.
        let resources = vec![
            Arc::new(Guarded::new(ListMcpResources::new(roster.clone()), guard)) as Arc<dyn Tool>,
            Arc::new(Guarded::new(ReadMcpResource::new(roster.clone()), guard)),
        ];
        let directories =
            Arc::new(Guarded::new(ReadMcpResourceDir::new(roster.clone()), guard)) as Arc<dyn Tool>;
        let mut pump = Pump {
            unanswered: roster.pending(),
            resources: Some(resources),
            directories: Some(directories),
            roster,
            deferred: deferred.clone(),
            guard: guard.clone(),
            seen: 0,
            progress: sender,
        };
        if startup == Startup::Settled {
            mcp.settled().await;
        }
        pump.drain();
        let pump = tokio::spawn(pump.run());

        let background = Background::with_limits(subagents);
        let shells = Shells::announced(tmrw_tools::scratch_dir().join("tasks"), background.clone());
        // A call a server runs as a task goes on with the background commands.
        mcp.roster().run_background_in(shells.clone());
        let services = Self {
            mcp,
            shells,
            background,
            deferred,
            pump,
            progress,
            reaper: None,
        };
        Ok((services, warnings))
    }

    /// The background commands are killed when the system is critically low on memory while the
    /// session is idle, as in Claude Code's interactive sessions.
    pub fn reap_under_pressure(&mut self) {
        self.reaper = Some(self.shells.reap_under_pressure());
    }

    pub fn shells(&self) -> Arc<Shells> {
        self.shells.clone()
    }

    pub fn background(&self) -> Arc<Background> {
        self.background.clone()
    }

    /// The tools of the servers, those that have arrived and those to come.
    pub fn deferred(&self) -> DeferredTools {
        self.deferred.clone()
    }

    /// The `mcp_servers` of the `system/init` line: each server with its state and where it is
    /// declared, those of an `--mcp-config` entry that failed validation left out.
    pub fn mcp_servers(&self) -> Vec<serde_json::Value> {
        let rejected = self.mcp.roster();
        let rejected = rejected.config_errors();
        self.mcp
            .servers()
            .into_iter()
            .filter(|server| rejected.iter().all(|error| error.name != server.name))
            .map(|server| {
                serde_json::json!({
                    "name": server.name,
                    "status": server.status.name(),
                    "source": server.scope.name(),
                })
            })
            .collect()
    }

    /// The `mcp_server_errors` of the `system/init` line: the `--mcp-config` entries that failed
    /// validation.
    pub fn mcp_server_errors(&self) -> Vec<serde_json::Value> {
        self.mcp
            .roster()
            .config_errors()
            .iter()
            .map(|error| {
                serde_json::json!({
                    "name": error.name,
                    "type": error.kind,
                    "message": error.message,
                })
            })
            .collect()
    }

    /// What `/mcp` reconnects, enables and disables.
    pub fn mcp_control(&self) -> Control {
        self.mcp.control()
    }

    /// `WaitForMcpServers`, for the registries built while a server is connecting.
    pub fn waiting(&self) -> WaitForMcpServers {
        WaitForMcpServers::new(self.mcp.roster())
    }

    /// The tool of a connected server named `name` (`mcp__server__tool`), as the server gives it:
    /// the permissions do not wrap it.
    ///
    /// # Errors
    /// Claude Code's messages: `name` is not an MCP tool name, or no server has it, with the names
    /// of those there are.
    pub fn mcp_tool(&self, name: &str, flag: &str) -> Result<Arc<dyn Tool>, String> {
        if !name.starts_with("mcp__") {
            return Err(format!(
                "tool {name} (passed via {flag}) must be an MCP tool"
            ));
        }
        let tools = self.mcp.tools();
        if let Some(tool) = tools.iter().find(|tool| tool.name() == name) {
            return Ok(Arc::new(tool.clone()));
        }
        let names = tools.iter().map(|tool| tool.name()).collect::<Vec<_>>();
        let available = if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        };
        Err(format!(
            "MCP tool {name} (passed via {flag}) not found. Available MCP tools: {available}"
        ))
    }

    /// What the system prompt says of the servers.
    pub fn note(&self) -> Option<String> {
        self.mcp.note()
    }

    pub fn progress(&self) -> watch::Receiver<Progress> {
        self.progress.clone()
    }

    /// Ends what the session started: the commands left in the background (`claude -p` waits for
    /// them; tmrw does not) and the MCP servers, those still connecting too.
    pub async fn shutdown(self) {
        self.pump.abort();
        if let Some(reaper) = self.reaper {
            reaper.abort();
        }
        self.shells.kill_all();
        self.mcp.shutdown().await;
    }
}

/// Carries what the servers bring to the session as they bring it.
struct Pump {
    roster: Roster,
    deferred: DeferredTools,
    guard: Guard,
    /// How many of the tools that arrived are in `deferred`.
    seen: usize,
    /// The servers `deferred` still expects an answer from.
    unanswered: usize,
    /// The resource tools, until a server that has resources connects and they join `deferred`.
    resources: Option<Vec<Arc<dyn Tool>>>,
    /// `ReadMcpResourceDirTool`, until a server that lists directories connects.
    directories: Option<Arc<dyn Tool>>,
    progress: watch::Sender<Progress>,
}

impl Pump {
    fn drain(&mut self) {
        // Read before the tools: a server counted as answered has its tools in already.
        let pending = self.roster.pending();
        let arrived = self.roster.tools_after(self.seen);
        self.seen += arrived.len();
        self.deferred.add(
            arrived
                .into_iter()
                .map(|tool| Arc::new(Guarded::new(tool, &self.guard)) as Arc<dyn Tool>),
        );
        if self.roster.offers_resources()
            && let Some(resources) = self.resources.take()
        {
            self.deferred.add(resources);
        }
        if self.roster.offers_directory_read()
            && let Some(directories) = self.directories.take()
        {
            self.deferred.add([directories]);
        }
        self.deferred.withdraw(self.roster.withdrawn());
        for _ in pending..self.unanswered {
            self.deferred.answered();
        }
        self.unanswered = self.unanswered.min(pending);
        let now = Progress::of(&self.roster);
        self.progress.send_if_modified(|before| {
            let changed = *before != now;
            *before = now;
            changed
        });
    }

    async fn run(mut self) {
        let mut changes = self.roster.changes();
        while changes.changed().await.is_ok() {
            self.drain();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_problems_are_the_failed_servers_then_the_tools_left_out() {
        let progress = Progress {
            failed: vec![("docs".into(), "timeout".into())],
            clashes: vec!["MCP tool `a_b` is left out".into()],
            ..Progress::default()
        };
        assert_eq!(
            progress.problems(),
            [
                "MCP server docs failed to connect: timeout",
                "MCP tool `a_b` is left out"
            ]
        );
    }
}
