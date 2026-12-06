//! What the server asks of the daemon: the state of a page, its deltas from a `seq`, and the
//! execution of a command. The daemon implements it on its registry of sessions; the tests on a
//! fake.

use std::fmt;
use std::sync::Arc;

use crate::terminal::Terminals;
use crate::workspace::Workspace;
use async_trait::async_trait;
use tmrw_web_types::{Command, Delta, DetailDelta, Reply, SessionDetail, Snapshot};
use tokio::sync::broadcast;

/// The deltas a client missed since its `seq`, then the live ones.
pub enum Follow<D> {
    /// The deltas after `since` that the backend still holds, in order, then the live feed. The
    /// two may overlap: the server drops what it already sent.
    From {
        missed: Vec<D>,
        live: broadcast::Receiver<D>,
    },
    /// `since` is older than what the backend keeps: the client starts over from a snapshot.
    Lost,
}

/// A command the backend refused, with why, for the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected(String);

impl Rejected {
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Rejected {}

#[async_trait]
pub trait Backend: Send + Sync + 'static {
    /// The Vue at its current `seq`.
    fn snapshot(&self) -> Snapshot;

    /// The deltas of the Vue after `since`; with no `since`, the live ones only.
    fn follow(&self, since: Option<u64>) -> Follow<Delta>;

    /// One session at its current `seq`; `None` for an unknown session.
    fn session(&self, id: &str) -> Option<SessionDetail>;

    /// The deltas of one session after `since`; `None` for an unknown session.
    fn follow_session(&self, id: &str, since: Option<u64>) -> Option<Follow<DetailDelta>>;

    /// Runs a command; a reply when it answers in place (`Reply`), `None` when its effect comes
    /// back as deltas.
    async fn execute(&self, command: Command) -> Result<Option<Reply>, Rejected>;

    /// Removes a session and its worktree bookkeeping; refused when the backend keeps them.
    async fn delete_session(&self, _id: &str) -> Result<(), Rejected> {
        Err(Rejected::new("this backend does not delete sessions"))
    }

    /// The persistent terminals of the daemon; `None` when it has none.
    fn terminals(&self) -> Option<Arc<dyn Terminals>> {
        None
    }

    /// The read-only page of a shared session; `None` for a token that is unknown, revoked or
    /// expired, and for a backend that shares nothing.
    fn shared_page(&self, _token: &str) -> Option<String> {
        None
    }

    /// The pages `Artifact` published, which `/a/<id>` serves; `None` when the daemon keeps none.
    fn artifacts(&self) -> Option<Arc<dyn tmrw_tools::ArtifactShelf>> {
        None
    }

    /// Fires the webhook trigger `id` of the project at `root` with its own `token`; refused when
    /// the backend hosts no triggers, the token is wrong or the trigger unknown.
    fn fire_trigger(
        &self,
        _root: &str,
        _id: &str,
        _token: &str,
        _payload: Option<&str>,
    ) -> Result<(), Rejected> {
        Err(Rejected::new("this backend hosts no triggers"))
    }

    /// What the API reads of the workspace; `None` when the daemon gives none.
    /// What the System page shows of the host, without the devices, which the server adds;
    /// `None` when the backend has no host to report.
    async fn system(&self) -> Option<tmrw_web_types::SystemReport> {
        None
    }

    /// Where a new session of `project` would start; `None` when the backend has no hosts.
    async fn route(&self, _project: &str) -> Option<tmrw_web_types::HostRoute> {
        None
    }

    /// The Settings page read at `scope`; `None` when the backend keeps no settings.
    fn settings(&self, _scope: &str) -> Option<Result<tmrw_web_types::SettingsDoc, Rejected>> {
        None
    }

    fn workspace(&self) -> Option<Arc<Workspace>> {
        None
    }

    /// The skills, agents, servers and instructions the sessions of `project` load; `None` when
    /// the backend keeps none.
    fn extensions(&self, _project: Option<&str>) -> Option<tmrw_web_types::Extensions> {
        None
    }

    /// The sessions of the history by day, those that match `q`, `state` and `repo`; `None`
    /// when the backend keeps no journal.
    fn history(
        &self,
        _q: &str,
        _state: Option<tmrw_web_types::SessionState>,
        _repo: Option<&str>,
    ) -> Option<tmrw_web_types::History> {
        None
    }

    /// What the projects took of the spending; `None` when the backend keeps no journal.
    fn capacity(&self) -> Option<tmrw_web_types::CapacityReport> {
        None
    }

    /// The review of `period`; `None` when the backend keeps no journal.
    fn bilan(&self, _period: tmrw_web_types::BilanPeriod) -> Option<tmrw_web_types::Bilan> {
        None
    }

    /// The page of the objective `id`: `Some(None)` when there is none of that id.
    fn objective(&self, _id: &str) -> Option<Option<tmrw_web_types::ObjectiveDetail>> {
        None
    }

    /// What the New project dialog offers on `host`, the repositories of the org of `group` when
    /// it is linked to one; `None` when the backend adds no project.
    async fn discover(
        &self,
        _host: &str,
        _group: Option<&str>,
    ) -> Option<tmrw_web_types::Discovery> {
        None
    }

    /// The registry of the projects; `None` when the backend keeps none.
    fn registry(&self) -> Option<tmrw_web_types::ProjectRegistry> {
        None
    }

    /// The open pull requests of the projects; `None` when the backend follows none.
    async fn pull_requests(&self) -> Option<tmrw_web_types::PullRequests> {
        None
    }

    /// The file the notice `id` of the inbox names: its name and its bytes. `Some(None)` when
    /// there is no such notice or file, `None` when the backend has no inbox.
    async fn attachment(&self, _id: &str) -> Option<Option<(String, Vec<u8>)>> {
        None
    }

    /// The delivery of the pull request `number`: `Some(None)` when no project has it, `None`
    /// when the backend cannot read pull requests.
    async fn delivery(&self, _number: u32) -> Option<Option<tmrw_web_types::Delivery>> {
        None
    }

    /// The tickets of the projects, as their sources last showed them; `None` when the backend
    /// follows no source.
    fn tickets(&self) -> Option<Vec<tmrw_web_types::Ticket>> {
        None
    }

    /// Where the files attached to a new session are kept; `None` when the backend takes none.
    fn uploads(&self) -> Option<crate::Uploads> {
        None
    }

    /// The project the Code page reads, its id and its folder: `project` when the backend knows it,
    /// else its first one; `None` when it has none.
    fn code_root(&self, _project: Option<&str>) -> Option<(String, std::path::PathBuf)> {
        None
    }
}
