//! One declared server: the state of its connection, and the supervisor that brings it back.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rmcp::RoleClient;
use rmcp::model::Prompt;
use rmcp::service::{Peer, RunningServiceCancellationToken};
use tmrw_tools::Approver;
use tokio::sync::{Notify, watch};

use crate::config::Scope;
use crate::connect::{Client, Failure, connect};
use crate::handler::{Handler, Roots, Sink};
use crate::options::Options;
use crate::transport::ServerTransport;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Known from what it listed last time: it starts on first use.
    Cached,
    /// Not answered yet: the first connection is under way.
    Connecting,
    Connected,
    /// The server died and is being brought back: the attempt under way or next (from 1), and
    /// how long until it starts, `None` while it runs.
    Reconnecting {
        attempt: usize,
        next_in: Option<Duration>,
    },
    /// Holds why: it never started, or could not be brought back.
    Failed(String),
    /// The server wants a sign-in: `tmrw mcp login`, then `/mcp reconnect`.
    NeedsAuth,
    /// Cut on purpose: it stays cut.
    Disabled,
}

impl Status {
    /// The `status` of Claude Code's `mcp_servers` entries: `connected`, `pending`, `failed`,
    /// `needs-auth` or `disabled`. A server that starts on first use is `pending`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Cached | Self::Connecting | Self::Reconnecting { .. } => "pending",
            Self::Failed(_) => "failed",
            Self::NeedsAuth => "needs-auth",
            Self::Disabled => "disabled",
        }
    }
}

/// A count of what happened to the servers or their tools: whoever watches the servers waits on
/// it. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Changes(Arc<watch::Sender<u64>>);

impl Changes {
    pub(crate) fn new() -> Self {
        Self(Arc::new(watch::channel(0).0))
    }

    pub(crate) fn notify(&self) {
        self.0.send_modify(|count| *count += 1);
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.subscribe()
    }
}

/// The connection of a server. Only a live one holds its peer and the means to close it, and
/// `Disabled` is final: no transition leaves it.
enum Link {
    /// `resources`: whether it declared resources last time.
    Cached {
        resources: bool,
    },
    Connecting,
    Connected {
        peer: Peer<RoleClient>,
        cancel: RunningServiceCancellationToken,
    },
    /// `next`: when the attempt starts, `None` once it runs.
    Reconnecting {
        attempt: usize,
        next: Option<Instant>,
    },
    Failed(String),
    NeedsAuth,
    Disabled,
}

impl Link {
    fn live(client: &Client) -> Self {
        Self::Connected {
            peer: client.peer().clone(),
            cancel: client.cancellation_token(),
        }
    }

    fn status(&self) -> Status {
        match self {
            Self::Cached { .. } => Status::Cached,
            Self::Connecting => Status::Connecting,
            Self::Connected { .. } => Status::Connected,
            Self::Reconnecting { attempt, next } => Status::Reconnecting {
                attempt: *attempt,
                next_in: next.map(|at| at.saturating_duration_since(Instant::now())),
            },
            Self::Failed(why) => Status::Failed(why.clone()),
            Self::NeedsAuth => Status::NeedsAuth,
            Self::Disabled => Status::Disabled,
        }
    }
}

pub(crate) struct Server {
    name: String,
    scope: Scope,
    link: Mutex<Link>,
    /// Wakes the connection attempt or the supervisor out of its wait when the server is stopped.
    wake: Notify,
    /// Wakes the attempt of a cached server when it is first used.
    wanted: Notify,
    changes: Changes,
    /// The prompts the server listed when it last connected or said they changed.
    prompts: Mutex<Vec<Prompt>>,
    /// Who the calls under way would ask, latest last: whom a request of the server goes to. A
    /// request cannot say which call it belongs to, so with two calls at once (two subagents), it
    /// goes to the person of the latest.
    askers: Mutex<Vec<Arc<dyn Approver>>>,
    /// The calls in a row that the transport failed: past `LOST_AFTER`, the server is down.
    transport_errors: AtomicUsize,
    options: Options,
}

/// How many calls in a row a transport may fail before its server is taken for down.
const LOST_AFTER: usize = 3;

/// How long a call waits for a server being restarted before it gives up.
const RESTART_WAIT: Duration = Duration::from_secs(10);

impl Server {
    /// A server whose first attempt to connect is yet to come, or under way.
    pub(crate) fn connecting(name: String, scope: Scope, changes: Changes) -> Self {
        Self::with(name, scope, changes, Link::Connecting)
    }

    /// A server known from what it listed last time, which starts on first use.
    pub(crate) fn cached(name: String, scope: Scope, changes: Changes, resources: bool) -> Self {
        Self::with(name, scope, changes, Link::Cached { resources })
    }

    /// A server whose first attempt could not even start.
    pub(crate) fn failed_at_start(
        name: String,
        scope: Scope,
        changes: Changes,
        why: String,
    ) -> Self {
        Self::with(name, scope, changes, Link::Failed(why))
    }

    /// A server the user keeps off: rejected from `.mcp.json`, or cut with `/mcp disable`.
    pub(crate) fn disabled_at_start(name: String, scope: Scope, changes: Changes) -> Self {
        Self::with(name, scope, changes, Link::Disabled)
    }

    fn with(name: String, scope: Scope, changes: Changes, link: Link) -> Self {
        Self {
            name,
            scope,
            link: Mutex::new(link),
            wake: Notify::new(),
            wanted: Notify::new(),
            changes,
            prompts: Mutex::default(),
            askers: Mutex::default(),
            transport_errors: AtomicUsize::new(0),
            options: Options::default(),
        }
    }

    /// The same server with the options of its entry.
    pub(crate) fn with_options(mut self, options: Options) -> Self {
        self.options = options;
        self
    }

    pub(crate) fn options(&self) -> &Options {
        &self.options
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }

    pub(crate) fn status(&self) -> Status {
        self.link().status()
    }

    /// The peer to call, or why there is none.
    pub(crate) fn peer(&self) -> Result<Peer<RoleClient>, String> {
        match &*self.link() {
            Link::Connected { peer, .. } => Ok(peer.clone()),
            Link::Cached { .. } => Err(format!(
                "MCP server {} starts on first use and is not started yet.",
                self.name
            )),
            Link::Connecting => Err(format!(
                "MCP server {} is still connecting. Try again in a few seconds.",
                self.name
            )),
            Link::Reconnecting { .. } => Err(format!(
                "MCP server {} is being restarted after it went down. Try again.",
                self.name
            )),
            Link::Failed(why) => Err(format!("MCP server {} is not connected: {why}", self.name)),
            Link::NeedsAuth => Err(format!(
                "MCP server {} needs authentication. Ask the user to run `tmrw mcp login {}`, \
                 then `/mcp reconnect {}`.",
                self.name, self.name, self.name
            )),
            Link::Disabled => Err(format!("MCP server {} is disabled.", self.name)),
        }
    }

    /// Who a request of the server asks while a call is under way: the person the call would ask
    /// itself. They are no longer asked once the returned guard is dropped.
    pub(crate) fn asking(self: &Arc<Self>, asker: Arc<dyn Approver>) -> Asking {
        self.askers().push(asker.clone());
        Asking {
            server: self.clone(),
            asker,
        }
    }

    /// The person to ask, when a call is under way.
    pub(crate) fn asker(&self) -> Option<Arc<dyn Approver>> {
        self.askers().last().cloned()
    }

    fn askers(&self) -> MutexGuard<'_, Vec<Arc<dyn Approver>>> {
        self.askers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn prompts(&self) -> Vec<Prompt> {
        self.prompts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn set_prompts(&self, prompts: Vec<Prompt>) {
        *self.prompts.lock().unwrap_or_else(PoisonError::into_inner) = prompts;
        self.changes.notify();
    }

    /// The peer to call, once the server has started if it was waiting for its first use: what a
    /// call goes through. The wait ends with the attempt, which `MCP_TIMEOUT` bounds. A server
    /// being restarted is waited for up to `RESTART_WAIT`.
    pub(crate) async fn peer_on_use(&self) -> Result<Peer<RoleClient>, String> {
        let mut changes = self.changes.subscribe();
        if self.want() {
            while matches!(self.status(), Status::Connecting) {
                if changes.changed().await.is_err() {
                    break;
                }
            }
        }
        if matches!(*self.link(), Link::Reconnecting { .. }) {
            let back = async {
                while matches!(*self.link(), Link::Reconnecting { .. }) {
                    if changes.changed().await.is_err() {
                        break;
                    }
                }
            };
            let _ = tokio::time::timeout(RESTART_WAIT, back).await;
        }
        self.peer()
    }

    /// How a call through the transport went. A closed transport, or `LOST_AFTER` failures in a
    /// row, close the connection: the supervisor sees it end and brings the server back.
    pub(crate) fn transport_result(&self, error: Option<&rmcp::ServiceError>) {
        let lost = match error {
            None => {
                self.transport_errors.store(0, Ordering::Relaxed);
                return;
            }
            Some(rmcp::ServiceError::TransportClosed) => true,
            Some(rmcp::ServiceError::TransportSend(_)) => {
                self.transport_errors.fetch_add(1, Ordering::Relaxed) + 1 >= LOST_AFTER
            }
            Some(_) => return,
        };
        if !lost {
            return;
        }
        let mut link = self.link();
        if !matches!(*link, Link::Connected { .. }) {
            return;
        }
        let down = Link::Reconnecting {
            attempt: 1,
            next: None,
        };
        let before = std::mem::replace(&mut *link, down);
        let after = link.status();
        drop(link);
        self.transport_errors.store(0, Ordering::Relaxed);
        self.log_change(&Status::Connected, &after);
        self.changes.notify();
        if let Link::Connected { cancel, .. } = before {
            cancel.cancel();
        }
    }

    /// A cached server is wanted: its attempt starts. Returns whether it is connecting.
    fn want(&self) -> bool {
        let mut link = self.link();
        match *link {
            Link::Cached { .. } => *link = Link::Connecting,
            Link::Connecting => return true,
            _ => return false,
        }
        drop(link);
        self.wanted.notify_one();
        self.changes.notify();
        true
    }

    /// Resolves when the server is first used. Only a cached server waits for it.
    pub(crate) async fn wanted(&self) {
        if !matches!(*self.link(), Link::Cached { .. }) {
            return;
        }
        self.wanted.notified().await;
    }

    /// Whether the server is connected and declared resources when it did, or waits for its
    /// first use and declared them last time.
    pub(crate) fn offers_resources(&self) -> bool {
        match &*self.link() {
            Link::Connected { peer, .. } => peer
                .peer_info()
                .is_some_and(|info| info.capabilities.resources.is_some()),
            Link::Cached { resources } => *resources,
            _ => false,
        }
    }

    /// Whether the server is connected and declared directory listing, in the capability that
    /// Claude Code reads: `extensions["io.modelcontextprotocol/skills"].directoryRead`.
    pub(crate) fn offers_directory_read(&self) -> bool {
        match &*self.link() {
            Link::Connected { peer, .. } => peer.peer_info().is_some_and(|info| {
                info.capabilities
                    .extensions
                    .as_ref()
                    .and_then(|extensions| extensions.get("io.modelcontextprotocol/skills"))
                    .and_then(|skills| skills.get("directoryRead"))
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
            }),
            _ => false,
        }
    }

    /// Whether the server has not connected yet: it waits for its first use or is connecting.
    pub(crate) fn not_connected_yet(&self) -> bool {
        matches!(*self.link(), Link::Cached { .. } | Link::Connecting)
    }

    /// Cuts the server on purpose and wakes its supervisor.
    pub(crate) fn stop(&self) {
        let previous = std::mem::replace(&mut *self.link(), Link::Disabled);
        if let Link::Connected { cancel, .. } = previous {
            cancel.cancel();
        }
        self.wake.notify_one();
        self.changes.notify();
    }

    /// Starts over: a live connection is closed and the server is connecting again. Returns
    /// `false`, and changes nothing, when the server is disabled.
    pub(crate) fn restart(&self) -> bool {
        let mut link = self.link();
        if matches!(*link, Link::Disabled) {
            return false;
        }
        if let Link::Connected { cancel, .. } = std::mem::replace(&mut *link, Link::Connecting) {
            cancel.cancel();
        }
        drop(link);
        self.changes.notify();
        true
    }

    /// Brings a disabled server back to connecting. Returns `false` when it was not disabled.
    pub(crate) fn enable(&self) -> bool {
        let mut link = self.link();
        if !matches!(*link, Link::Disabled) {
            return false;
        }
        *link = Link::Connecting;
        drop(link);
        self.changes.notify();
        true
    }

    /// Resolves when the server is stopped. A wake-up left by an earlier stop, before the server
    /// was enabled again, does not count.
    pub(crate) async fn stopped(&self) {
        loop {
            self.wake.notified().await;
            if self.is_stopped() {
                return;
            }
        }
    }

    fn is_stopped(&self) -> bool {
        matches!(*self.link(), Link::Disabled)
    }

    /// Takes a live connection. A server stopped meanwhile closes it instead and returns `false`.
    pub(crate) fn connected(&self, client: &Client) -> bool {
        let mut link = self.link();
        if matches!(*link, Link::Disabled) {
            client.cancellation_token().cancel();
            return false;
        }
        let before = link.status();
        *link = Link::live(client);
        drop(link);
        self.transport_errors.store(0, Ordering::Relaxed);
        self.log_change(&before, &Status::Connected);
        self.changes.notify();
        true
    }

    /// Attempt `attempt` starts after `delay`. Returns `false`, and changes nothing, when the
    /// server was stopped.
    fn reconnecting(&self, attempt: usize, delay: Duration) -> bool {
        self.leave(Link::Reconnecting {
            attempt,
            next: Some(Instant::now() + delay),
        })
    }

    /// The attempt that was waiting starts.
    fn attempting(&self) {
        let mut link = self.link();
        if let Link::Reconnecting { next, .. } = &mut *link {
            *next = None;
        }
        drop(link);
        self.changes.notify();
    }

    pub(crate) fn failed(&self, why: impl Into<String>) {
        self.leave(Link::Failed(why.into()));
    }

    /// The connection was refused: a sign-in is wanted, or it failed.
    pub(crate) fn refused(&self, failure: Failure) {
        self.leave(match failure {
            Failure::NeedsAuth => Link::NeedsAuth,
            Failure::Failed(why) => Link::Failed(why),
        });
    }

    /// Replaces the link, unless the server is stopped: `Disabled` stays.
    fn leave(&self, next: Link) -> bool {
        let mut link = self.link();
        if matches!(*link, Link::Disabled) {
            return false;
        }
        let before = link.status();
        *link = next;
        let after = link.status();
        drop(link);
        self.log_change(&before, &after);
        self.changes.notify();
        true
    }

    /// One log line when the server goes down, comes back, or is given up: not one per attempt.
    fn log_change(&self, before: &Status, after: &Status) {
        let name = &self.name;
        match (before, after) {
            (Status::Connected, Status::Reconnecting { .. }) => {
                tracing::warn!(server = %name, "MCP server went down, restarting it");
            }
            (Status::Reconnecting { attempt, .. }, Status::Connected) => {
                tracing::info!(server = %name, attempt, "MCP server is back");
            }
            (Status::Reconnecting { .. } | Status::Connected, Status::Failed(why)) => {
                tracing::warn!(server = %name, %why, "MCP server is down");
            }
            _ => {}
        }
    }

    fn link(&self) -> MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A call under way: while it lasts, the server's requests ask its person.
pub(crate) struct Asking {
    server: Arc<Server>,
    asker: Arc<dyn Approver>,
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut askers = self.server.askers();
        if let Some(at) = askers
            .iter()
            .rposition(|asker| Arc::ptr_eq(asker, &self.asker))
        {
            askers.remove(at);
        }
    }
}

/// Waits for the connection of a server to end. A server that goes down is brought back after
/// each of the configured delays (1 s, 2 s, 5 s, 10 s, then 30 s, ten attempts); one that was cut
/// on purpose is not.
pub(crate) struct Supervisor {
    server: Arc<Server>,
    transport: Arc<dyn ServerTransport>,
    startup_timeout: Duration,
    delays: Arc<[Duration]>,
    roots: Roots,
    /// Where the tools of the server go, those it brings back after a restart too.
    tools: Arc<Sink>,
}

impl Supervisor {
    pub(crate) fn new(
        server: Arc<Server>,
        transport: Arc<dyn ServerTransport>,
        startup_timeout: Duration,
        delays: Arc<[Duration]>,
        roots: Roots,
        tools: Arc<Sink>,
    ) -> Self {
        Self {
            server,
            transport,
            startup_timeout,
            delays,
            roots,
            tools,
        }
    }

    pub(crate) async fn run(self, mut client: Client) {
        let server = &self.server;
        loop {
            let _ = client.waiting().await;
            if !self.transport.reconnectable() {
                server.failed("the connection closed");
                return;
            }
            let mut last = String::new();
            let mut revived = None;
            for (attempt, delay) in self.delays.iter().enumerate() {
                if !server.reconnecting(attempt + 1, *delay) {
                    return;
                }
                tokio::select! {
                    () = tokio::time::sleep(*delay) => {}
                    () = server.wake.notified() => {}
                }
                if server.is_stopped() {
                    return;
                }
                server.attempting();
                let handler = Handler::session(self.roots.clone(), self.tools.clone());
                match connect(
                    server.name(),
                    &*self.transport,
                    handler,
                    self.startup_timeout,
                )
                .await
                {
                    Ok(connected) => {
                        self.tools.admit(&connected);
                        revived = Some(connected.client);
                        break;
                    }
                    Err(Failure::NeedsAuth) => {
                        server.refused(Failure::NeedsAuth);
                        return;
                    }
                    Err(error) => last = error.to_string(),
                }
            }
            let Some(next) = revived else {
                server.failed(format!(
                    "the server went down and {} attempts to restart it failed: {last}",
                    self.delays.len()
                ));
                return;
            };
            if !server.connected(&next) {
                return;
            }
            client = next;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_server_stays_disabled() {
        let server = Server::failed_at_start(
            "fake".into(),
            Scope::Project,
            Changes::new(),
            "never started".into(),
        );
        assert_eq!(server.status(), Status::Failed("never started".into()));
        assert_eq!(
            server.peer().unwrap_err(),
            "MCP server fake is not connected: never started"
        );

        server.stop();
        assert!(!server.reconnecting(1, Duration::ZERO));
        server.failed("late failure");
        assert_eq!(server.status(), Status::Disabled);
        assert_eq!(server.peer().unwrap_err(), "MCP server fake is disabled.");
    }
}
