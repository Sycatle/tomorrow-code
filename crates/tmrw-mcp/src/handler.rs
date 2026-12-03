//! What tmrw answers a server: the roots of the session, and the notice that its tools changed.

#![allow(deprecated)] // `roots/list`, deprecated by SEP-2577, is what Claude Code answers.

use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

use rmcp::model::{
    ClientCapabilities, ClientConfig, CustomNotification, ElicitRequestParams, ElicitResult,
    ElicitationAction, ElicitationCapability, ErrorData, FormElicitationCapability, Implementation,
    ListRootsResult, Root, RootsCapabilities, UrlElicitationCapability,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ClientHandler, RoleClient};
use tokio::sync::watch;

use crate::cache::Remembered;
use crate::channel::Channels;
use crate::connect::{Connected, list_prompts};
use crate::elicit::{ElicitationHooks, elicit};
use crate::manager::{Limits, Roster};
use crate::oauth::Browser;
use crate::server::Server;

/// The working directories of the session, which the servers read with `roots/list`; they hear
/// of a change through `notifications/roots/list_changed`. Cheap to clone: every clone is the
/// same set.
#[derive(Debug, Clone)]
pub struct Roots {
    dirs: Arc<RwLock<Vec<PathBuf>>>,
    changes: Arc<watch::Sender<u64>>,
}

impl Roots {
    pub fn new(dirs: Vec<PathBuf>) -> Self {
        Self {
            dirs: Arc::new(RwLock::new(dirs)),
            changes: Arc::new(watch::channel(0).0),
        }
    }

    /// Replaces the set. The connected servers are told when it differs.
    pub fn set(&self, dirs: Vec<PathBuf>) {
        let mut current = self.dirs.write().unwrap_or_else(PoisonError::into_inner);
        if *current == dirs {
            return;
        }
        *current = dirs;
        drop(current);
        self.changes.send_modify(|count| *count += 1);
    }

    /// The directories, in the order they were given.
    pub fn dirs(&self) -> Vec<PathBuf> {
        self.dirs
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// One `file://` root for each directory, which is absolute.
    fn listed(&self) -> ListRootsResult {
        let dirs = self.dirs.read().unwrap_or_else(PoisonError::into_inner);
        let roots = dirs
            .iter()
            .filter_map(|dir| reqwest::Url::from_file_path(dir).ok())
            .map(|uri| Root::new(uri.to_string()))
            .collect();
        ListRootsResult::new(roots)
    }
}

/// Where the tools and the prompts of a server go, when it connects and when it says they changed.
/// What a server that may start on first use lists on connecting is kept for the next sessions.
pub(crate) struct Sink {
    roster: Roster,
    server: Arc<Server>,
    limits: Limits,
    remembered: Option<Remembered>,
    /// Where a page the server asks the user to open goes.
    browser: Arc<dyn Browser>,
    hooks: Option<Arc<dyn ElicitationHooks>>,
    channels: Channels,
}

impl Sink {
    pub(crate) fn new(
        roster: Roster,
        server: Arc<Server>,
        limits: Limits,
        remembered: Option<Remembered>,
        browser: Arc<dyn Browser>,
        hooks: Option<Arc<dyn ElicitationHooks>>,
        channels: Channels,
    ) -> Self {
        Self {
            roster,
            server,
            limits,
            remembered,
            browser,
            hooks,
            channels,
        }
    }

    pub(crate) fn admit(&self, connected: &Connected) {
        self.roster
            .admit(&self.server, self.limits, &connected.tools);
        self.roster
            .relist_skills(&self.server, connected.client.peer().clone());
        self.server.set_prompts(connected.prompts.clone());
        if let Some(info) = connected.client.peer_info() {
            self.channels.connected(
                self.server.name(),
                &info.capabilities,
                connected.client.peer().clone(),
            );
        }
        if let Some(remembered) = &self.remembered {
            let resources = connected
                .client
                .peer_info()
                .is_some_and(|info| info.capabilities.resources.is_some());
            remembered.keep(
                self.server.name(),
                &connected.tools,
                &connected.prompts,
                resources,
            );
        }
    }
}

/// The client side of one connection.
pub(crate) struct Handler {
    roots: Roots,
    sink: Option<Arc<Sink>>,
}

impl Handler {
    /// A connection of the session: the tools a server adds later join the others.
    pub(crate) fn session(roots: Roots, tools: Arc<Sink>) -> Self {
        Self {
            roots,
            sink: Some(tools),
        }
    }

    /// A connection that only looks at the server, as `tmrw mcp debug` does.
    pub(crate) fn probe(roots: Roots) -> Self {
        Self { roots, sink: None }
    }
}

impl ClientHandler for Handler {
    fn get_info(&self) -> ClientConfig {
        let mut roots = RootsCapabilities::default();
        roots.list_changed = Some(true);
        let mut capabilities = ClientCapabilities::default();
        capabilities.roots = Some(roots);
        if let Some(sink) = &self.sink {
            // A bare capability, `{}`, for a server that rejects the fields it does not know.
            capabilities.elicitation = Some(match sink.server.options().bare_elicitation {
                true => ElicitationCapability::new(),
                false => ElicitationCapability::new()
                    .with_form(FormElicitationCapability::default())
                    .with_url(UrlElicitationCapability::new()),
            });
            // A server may run a call as a task, which then moves to the background.
            if sink.limits.tasks {
                capabilities
                    .extensions
                    .get_or_insert_with(Default::default)
                    .insert(
                        rmcp::model::TASKS_EXTENSION_ID.to_owned(),
                        Default::default(),
                    );
            }
        }
        ClientConfig::new(
            capabilities,
            Implementation::new("tmrw", env!("CARGO_PKG_VERSION")),
        )
    }

    async fn list_roots(
        &self,
        _context: RequestContext<RoleClient>,
    ) -> Result<ListRootsResult, ErrorData> {
        Ok(self.roots.listed())
    }

    /// The tools are listed again; the new ones join the session. One that is gone stays known,
    /// and the server answers a call to it.
    async fn on_tool_list_changed(&self, context: NotificationContext<RoleClient>) {
        let Some(sink) = &self.sink else {
            return;
        };
        if let Ok(tools) = context.peer.list_all_tools().await {
            sink.roster.admit(&sink.server, sink.limits, &tools);
        }
    }

    /// Asks the person the running call would ask; with nobody, the request is declined.
    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let Some(sink) = &self.sink else {
            return Ok(ElicitResult::new(ElicitationAction::Decline));
        };
        let asker = sink.server.asker();
        // A request the server cancels, or a call stopped meanwhile, closes the dialog.
        tokio::select! {
            answer = elicit(sink.server.name(), asker, &*sink.browser, sink.hooks.as_deref(), request) => Ok(answer),
            () = context.ct.cancelled() => Ok(ElicitResult::new(ElicitationAction::Cancel)),
        }
    }

    async fn on_custom_notification(
        &self,
        notification: CustomNotification,
        _context: NotificationContext<RoleClient>,
    ) {
        if let Some(sink) = &self.sink {
            sink.channels.notified(sink.server.name(), &notification);
        }
    }

    async fn on_prompt_list_changed(&self, context: NotificationContext<RoleClient>) {
        if let Some(sink) = &self.sink {
            sink.server.set_prompts(list_prompts(&context.peer).await);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_are_file_uris_and_only_a_different_set_is_announced() {
        let roots = Roots::new(vec![PathBuf::from("/work/my project")]);
        let changes = roots.changes();
        let uris = |roots: &Roots| {
            roots
                .listed()
                .roots
                .into_iter()
                .map(|root| root.uri)
                .collect::<Vec<_>>()
        };
        assert_eq!(uris(&roots), ["file:///work/my%20project"]);

        roots.set(vec![PathBuf::from("/work/my project")]);
        assert!(!changes.has_changed().unwrap());
        roots.set(vec![
            PathBuf::from("/work/my project"),
            PathBuf::from("/lib"),
        ]);
        assert!(changes.has_changed().unwrap());
        assert_eq!(uris(&roots), ["file:///work/my%20project", "file:///lib"]);
    }
}
