//! What tmrw answers a server: the roots of the session, and the notice that its tools changed.

#![allow(deprecated)] // `roots/list`, deprecated by SEP-2577, is what Claude Code answers.

use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};

use rmcp::model::{
    ClientCapabilities, ClientConfig, ErrorData, Implementation, ListRootsResult, Root,
    RootsCapabilities,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ClientHandler, RoleClient};
use tokio::sync::watch;

use crate::manager::{Limits, Roster};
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

/// Where the tools of a server go when it says they changed.
pub(crate) struct ToolSink {
    roster: Roster,
    server: Arc<Server>,
    limits: Limits,
}

impl ToolSink {
    pub(crate) fn new(roster: Roster, server: Arc<Server>, limits: Limits) -> Self {
        Self {
            roster,
            server,
            limits,
        }
    }

    pub(crate) fn admit(&self, tools: &[rmcp::model::Tool]) {
        self.roster.admit(&self.server, self.limits, tools);
    }
}

/// The client side of one connection.
pub(crate) struct Handler {
    roots: Roots,
    tools: Option<Arc<ToolSink>>,
}

impl Handler {
    /// A connection of the session: the tools a server adds later join the others.
    pub(crate) fn session(roots: Roots, tools: Arc<ToolSink>) -> Self {
        Self {
            roots,
            tools: Some(tools),
        }
    }

    /// A connection that only looks at the server, as `tmrw mcp debug` does.
    pub(crate) fn probe(roots: Roots) -> Self {
        Self { roots, tools: None }
    }
}

impl ClientHandler for Handler {
    fn get_info(&self) -> ClientConfig {
        let mut roots = RootsCapabilities::default();
        roots.list_changed = Some(true);
        let mut capabilities = ClientCapabilities::default();
        capabilities.roots = Some(roots);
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
        let Some(sink) = &self.tools else {
            return;
        };
        if let Ok(tools) = context.peer.list_all_tools().await {
            sink.admit(&tools);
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
