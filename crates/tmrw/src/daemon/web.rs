//! The web server of the daemon (spec 2-web § 1): `tmrw-web` bound on 127.0.0.1, on the port of
//! `web.port`, with a backend on the daemon's sessions. The Vue lists the sessions of [`Jobs`] and
//! follows their cards; a session page projects the events its worker sends over the control
//! channel, from the moment the daemon hears them.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use tmrw_core::SessionId;
use tmrw_web::{
    Backend, DEFAULT_PORT, Devices, Follow, Rejected, SessionIdentity, SessionProjection,
    Terminals, WebServer, WebSettings,
};
use tmrw_web_types::{
    Change, Command, Delta, DetailDelta, PermissionMode, Reply, Routine, Session, SessionDetail,
    SessionState, Snapshot,
};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use super::jobs::{Card, JobState, Jobs, Launch};
use super::protocol::RpcError;
use super::routines::Routines;
use super::terminals::TerminalHost;

/// Deltas of the Vue kept for a client that comes back with its `seq`.
const KEPT: usize = 512;
/// Room of the live feeds; a client further behind starts over from a snapshot.
const LIVE: usize = 256;

/// Binds the server and serves it, with the task that follows the cards; `None` when the port is
/// taken or the user file is invalid, which the log says.
pub async fn start(
    jobs: Arc<Jobs>,
    routines: Arc<Routines>,
    journal: Option<PathBuf>,
    log: impl Fn(&str) + Send + Sync + 'static,
) -> Option<Vec<JoinHandle<()>>> {
    let dirs = tmrw_config::Dirs::from_env().ok()?;
    let cwd = std::env::current_dir().unwrap_or_default();
    let settings = match tmrw_config::Config::load(&cwd, dirs.config()).web() {
        Ok(web) => WebSettings::new(web.port.unwrap_or(DEFAULT_PORT), web.allowed_hosts),
        Err(error) => {
            log(&format!("[web] not started: {error}"));
            return None;
        }
    };
    let backend = Arc::new(DaemonBackend::new(jobs, routines, dirs.data(), journal));
    let server = match WebServer::bind(&settings, backend.clone(), Devices::new(dirs.data())).await
    {
        Ok(server) => server,
        Err(error) => {
            log(&format!("[web] not started: {error}"));
            return None;
        }
    };
    if let Ok(address) = server.local_addr() {
        log(&format!("[web] listening on http://{address}"));
    }
    let follow = tokio::spawn(backend.clone().follow_cards());
    let news = tokio::spawn(backend.clone().follow_news());
    let serve = tokio::spawn(async move {
        if let Err(error) = server.serve(std::future::pending()).await {
            log(&format!("[web] stopped: {error}"));
        }
    });
    Some(vec![follow, news, serve])
}

/// The backend of the server on the daemon's sessions.
struct DaemonBackend {
    jobs: Arc<Jobs>,
    routines: Arc<Routines>,
    terminals: Arc<TerminalHost>,
    data: PathBuf,
    /// Where `Artifact` keeps its pages; `None` without a journal.
    shelf: Option<Arc<dyn tmrw_tools::ArtifactShelf>>,
    vue: Mutex<Vue>,
    live: broadcast::Sender<Delta>,
    /// The pages of the sessions heard since the daemon started.
    pages: Mutex<HashMap<String, Page>>,
}

/// A session page: its projection, the deltas kept for a client that comes back, the live feed.
struct Page {
    projection: SessionProjection,
    kept: VecDeque<DetailDelta>,
    live: broadcast::Sender<DetailDelta>,
}

impl Page {
    fn new(card: &Card) -> Self {
        Self {
            projection: page(card),
            kept: VecDeque::new(),
            live: broadcast::channel(LIVE).0,
        }
    }

    fn take(&mut self, deltas: Vec<DetailDelta>) {
        for delta in deltas {
            if self.kept.len() == KEPT {
                self.kept.pop_front();
            }
            self.kept.push_back(delta.clone());
            let _ = self.live.send(delta);
        }
    }

    /// The deltas after `since`, then the live feed; `Lost` when some left the window.
    fn follow(&self, since: Option<u64>) -> Follow<DetailDelta> {
        let live = self.live.subscribe();
        let seq = self.projection.seq();
        let Some(since) = since.filter(|since| *since != seq) else {
            return Follow::From {
                missed: Vec::new(),
                live,
            };
        };
        let oldest = self.kept.front().map_or(seq + 1, |delta| delta.seq);
        if since > seq || oldest > since + 1 {
            return Follow::Lost;
        }
        Follow::From {
            missed: self
                .kept
                .iter()
                .filter(|delta| delta.seq > since)
                .cloned()
                .collect(),
            live,
        }
    }
}

impl DaemonBackend {
    fn new(
        jobs: Arc<Jobs>,
        routines: Arc<Routines>,
        data: &Path,
        journal: Option<PathBuf>,
    ) -> Self {
        Self {
            jobs,
            routines,
            terminals: Arc::new(TerminalHost::new()),
            data: data.to_owned(),
            shelf: journal.map(|journal| {
                Arc::new(crate::artifacts::JournalShelf::new(journal, String::new()))
                    as Arc<dyn tmrw_tools::ArtifactShelf>
            }),
            vue: Mutex::new(Vue::default()),
            live: broadcast::channel(LIVE).0,
            pages: Mutex::default(),
        }
    }

    fn pages(&self) -> MutexGuard<'_, HashMap<String, Page>> {
        self.pages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Projects what the sessions do on their pages, until the daemon ends. A feed that lagged
    /// leaves holes: the pages start over.
    async fn follow_news(self: Arc<Self>) {
        let mut news = self.jobs.follow_news();
        loop {
            match news.recv().await {
                Ok(item) => self.hear(&item),
                Err(broadcast::error::RecvError::Lagged(_)) => self.pages().clear(),
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }

    fn hear(&self, item: &serde_json::Value) {
        let Some(id) = item["id"].as_str() else {
            return;
        };
        let mut pages = self.pages();
        let page = match pages.get_mut(id) {
            Some(page) => page,
            None => {
                let Some(card) = self.card(id) else {
                    return;
                };
                pages
                    .entry(id.to_owned())
                    .or_insert_with(|| Page::new(&card))
            }
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        if let Some(text) = item["prompt"].as_str() {
            page.projection.submitted(text.to_owned(), now as i64);
        } else if let Ok(event) = serde_json::from_value::<tmrw_core::Event>(item["event"].clone())
        {
            let deltas = page.projection.apply(&event, now);
            page.take(deltas);
        }
    }

    fn vue(&self) -> MutexGuard<'_, Vue> {
        self.vue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Turns each change of the cards into deltas of the Vue, until the daemon ends.
    async fn follow_cards(self: Arc<Self>) {
        let mut changes = self.jobs.changes();
        loop {
            self.sync();
            if changes.changed().await.is_err() {
                break;
            }
        }
        self.terminals.shutdown();
    }

    /// Puts the Vue in line with the cards and the routines, and sends the deltas it took.
    fn sync(&self) {
        let cards = self.jobs.list();
        self.pages()
            .retain(|id, _| cards.iter().any(|card| &card.id == id));
        let deltas = self.vue().refresh(&cards, self.routines.listing());
        for delta in deltas {
            let _ = self.live.send(delta);
        }
    }

    fn routine(&self, id: &str, op: &str) -> Result<Option<Reply>, Rejected> {
        self.routines.act(id, op).map_err(Rejected::new)?;
        self.sync();
        Ok(None)
    }

    fn card(&self, id: &str) -> Option<Card> {
        self.jobs.list().into_iter().find(|card| card.id == id)
    }

    fn spawn(&self, project: &str, text: String, args: Vec<String>) -> Result<Reply, Rejected> {
        let cwd = PathBuf::from(project);
        if !cwd.is_dir() {
            return Err(Rejected::new(format!("{project} is not a folder")));
        }
        let id = crate::session::uuid();
        let launch = Launch {
            id: id.clone(),
            name: None,
            cwd,
            exe: std::env::current_exe().unwrap_or_default(),
            args,
            prompt: Some(text).filter(|text| !text.trim().is_empty()),
            env: std::env::vars()
                .filter(|(name, _)| name != "TMRW_JOB_ID")
                .collect(),
            resume_from: None,
        };
        self.jobs.spawn(launch).map_err(refused)?;
        Ok(Reply::Started { session: id })
    }
}

fn refused(error: RpcError) -> Rejected {
    Rejected::new(error.message)
}

#[async_trait]
impl Backend for DaemonBackend {
    fn snapshot(&self) -> Snapshot {
        let vue = self.vue();
        Snapshot {
            seq: vue.seq,
            sessions: vue.rows.values().cloned().collect(),
            routines: vue.routines.values().cloned().collect(),
            ..Snapshot::default()
        }
    }

    fn follow(&self, since: Option<u64>) -> Follow<Delta> {
        let vue = self.vue();
        let live = self.live.subscribe();
        match vue.after(since) {
            Some(missed) => Follow::From { missed, live },
            None => Follow::Lost,
        }
    }

    fn session(&self, id: &str) -> Option<SessionDetail> {
        let card = self.card(id)?;
        Some(
            self.pages()
                .entry(card.id.clone())
                .or_insert_with(|| Page::new(&card))
                .projection
                .detail(),
        )
    }

    fn follow_session(&self, id: &str, since: Option<u64>) -> Option<Follow<DetailDelta>> {
        let card = self.card(id)?;
        Some(
            self.pages()
                .entry(card.id.clone())
                .or_insert_with(|| Page::new(&card))
                .follow(since),
        )
    }

    fn artifacts(&self) -> Option<Arc<dyn tmrw_tools::ArtifactShelf>> {
        self.shelf.clone()
    }

    fn fire_trigger(
        &self,
        root: &str,
        id: &str,
        token: &str,
        payload: Option<&str>,
    ) -> Result<(), Rejected> {
        self.routines
            .webhook(Path::new(root), id, token, payload, false)
            .map_err(Rejected::new)
    }

    async fn execute(&self, command: Command) -> Result<Option<Reply>, Rejected> {
        let exe = || std::env::current_exe().unwrap_or_default();
        match command {
            Command::StartSession { session } => {
                let mut args = Vec::new();
                if let Some(model) = session.model {
                    args.push(format!("--model={model}"));
                }
                if let Some(effort) = session.effort {
                    args.push(format!("--effort={effort}"));
                }
                if let Some(agent) = session.agent {
                    args.push(format!("--agent={agent}"));
                }
                if let Some(cents) = session.budget_cents.filter(|cents| *cents > 0) {
                    args.push(format!("--max-budget-usd={:.2}", cents as f64 / 100.0));
                }
                self.spawn(&session.project, session.text, args).map(Some)
            }
            Command::Intent {
                text, autonomous, ..
            } if autonomous.unwrap_or_else(|| {
                tmrw_core::Depth::choose(&text) == tmrw_core::Depth::Autonomous
            }) =>
            {
                let journal = self.data.join("journal.db");
                let launched = super::intent::launch(
                    Some(&journal),
                    &serde_json::json!({ "intention": text }),
                )
                .map_err(|error| Rejected::new(error.message))?;
                Ok(Some(Reply::Framing {
                    node: launched["node"].as_u64().unwrap_or_default(),
                }))
            }
            Command::Intent {
                text,
                project: Some(project),
                ..
            } => self.spawn(&project, text, Vec::new()).map(Some),
            Command::Intent { project: None, .. } => Ok(Some(Reply::AskProject)),
            Command::Session {
                session,
                command: tmrw_core::Command::Prompt { text, .. },
            } => {
                self.jobs.reply(&session, &text).await.map_err(refused)?;
                Ok(None)
            }
            Command::Session { session, command } => {
                if self.jobs.command(&session, &command) {
                    Ok(None)
                } else {
                    Err(Rejected::new("the session is not connected"))
                }
            }
            Command::BranchSession { id } => {
                let card = self
                    .card(&id)
                    .ok_or_else(|| Rejected::new("no such session"))?;
                let branch = crate::session::uuid();
                let launch = Launch {
                    id: branch.clone(),
                    name: None,
                    cwd: card.cwd,
                    exe: exe(),
                    args: card.args,
                    prompt: None,
                    env: std::env::vars()
                        .filter(|(name, _)| name != "TMRW_JOB_ID")
                        .collect(),
                    resume_from: Some(id),
                };
                self.jobs.spawn(launch).map_err(refused)?;
                Ok(Some(Reply::Started { session: branch }))
            }
            Command::RenameSession { id, name } => {
                let name = name.trim();
                if name.is_empty() {
                    return Err(Rejected::new("the name is empty"));
                }
                let card = self
                    .card(&id)
                    .ok_or_else(|| Rejected::new("no such session"))?;
                let journal = tmrw_store::Journal::open(self.data.join("journal.db"))
                    .map_err(|error| Rejected::new(error.to_string()))?;
                journal
                    .open_session(&id, &card.cwd.display().to_string())
                    .and_then(|()| journal.record_title(&id, tmrw_store::TitleKind::Custom, name))
                    .map_err(|error| Rejected::new(error.to_string()))?;
                self.jobs.rename(&id, name).map_err(refused)?;
                Ok(None)
            }
            Command::PauseSession { id } => {
                self.jobs.stop(&id).map_err(refused)?;
                Ok(None)
            }
            Command::ResumeSession { id } | Command::Retry { id } => {
                self.jobs.respawn(&id, exe()).await.map_err(refused)?;
                Ok(None)
            }
            Command::RunRoutine { id } => self.routine(&id, "run"),
            Command::PauseRoutine { id, paused } => {
                self.routine(&id, if paused { "pause" } else { "resume" })
            }
            Command::DeleteRoutine { id } => self.routine(&id, "rm"),
            Command::RevokeDevice { name } => {
                Devices::new(&self.data)
                    .revoke_named(&name)
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            _ => Err(Rejected::new("the daemon does not run this command yet")),
        }
    }

    async fn delete_session(&self, id: &str) -> Result<(), Rejected> {
        self.jobs.remove(id).map(drop).map_err(refused)
    }

    fn terminals(&self) -> Option<Arc<dyn Terminals>> {
        Some(self.terminals.clone())
    }

    fn shared_page(&self, token: &str) -> Option<String> {
        tmrw_store::Journal::open(self.data.join("journal.db"))
            .and_then(|journal| journal.shared_page(token))
            .ok()
            .flatten()
    }
}

/// The rows of the sessions, numbered as they change.
#[derive(Default)]
struct Vue {
    seq: u64,
    rows: BTreeMap<String, Session>,
    routines: BTreeMap<String, Routine>,
    kept: VecDeque<Delta>,
}

impl Vue {
    /// Puts the rows in line with the cards; the deltas it took.
    fn refresh(&mut self, cards: &[Card], routines: Vec<Routine>) -> Vec<Delta> {
        let rows: BTreeMap<String, Session> = cards
            .iter()
            .map(|card| (card.id.clone(), row(card)))
            .collect();
        let mut changes: Vec<Change> = self
            .rows
            .keys()
            .filter(|id| !rows.contains_key(*id))
            .map(|id| Change::SessionRemove { id: id.clone() })
            .collect();
        changes.extend(
            rows.iter()
                .filter(|(id, row)| self.rows.get(*id) != Some(row))
                .map(|(_, row)| Change::SessionUpsert { value: row.clone() }),
        );
        self.rows = rows;
        let routines: BTreeMap<String, Routine> = routines
            .into_iter()
            .map(|routine| (routine.id.clone(), routine))
            .collect();
        changes.extend(
            self.routines
                .keys()
                .filter(|id| !routines.contains_key(*id))
                .map(|id| Change::RoutineRemove { id: id.clone() }),
        );
        changes.extend(
            routines
                .iter()
                .filter(|(id, routine)| self.routines.get(*id) != Some(routine))
                .map(|(_, routine)| Change::RoutineUpsert {
                    value: routine.clone(),
                }),
        );
        self.routines = routines;
        changes
            .into_iter()
            .map(|change| {
                self.seq += 1;
                let delta = Delta {
                    seq: self.seq,
                    change,
                };
                if self.kept.len() == KEPT {
                    self.kept.pop_front();
                }
                self.kept.push_back(delta.clone());
                delta
            })
            .collect()
    }

    /// The deltas after `since`; `None` when some left the window.
    fn after(&self, since: Option<u64>) -> Option<Vec<Delta>> {
        let Some(since) = since.filter(|since| *since != self.seq) else {
            return Some(Vec::new());
        };
        if since > self.seq {
            return None;
        }
        let oldest = self.kept.front().map_or(self.seq + 1, |delta| delta.seq);
        (oldest <= since + 1).then(|| {
            self.kept
                .iter()
                .filter(|delta| delta.seq > since)
                .cloned()
                .collect()
        })
    }
}

fn row(card: &Card) -> Session {
    let (state, status) = match card.state {
        JobState::Starting => (SessionState::Working, "démarre".to_owned()),
        JobState::Working => (SessionState::Working, String::new()),
        JobState::Waiting => (
            SessionState::Waiting,
            card.waiting_for.clone().unwrap_or_default(),
        ),
        JobState::Idle => (SessionState::Waiting, "attend un message".to_owned()),
        JobState::Unresponsive => (SessionState::Failed, "ne répond plus".to_owned()),
        JobState::Exited if card.crashes > 0 => (SessionState::Failed, "arrêtée".to_owned()),
        JobState::Exited => (SessionState::Done, String::new()),
    };
    Session {
        id: card.id.clone(),
        title: card.name.clone(),
        project: card.cwd.display().to_string(),
        branch: String::new(),
        state,
        status,
        account: String::new(),
        started_at: card.started as i64,
        ended_at: (card.state == JobState::Exited).then_some(card.updated as i64),
        objective: None,
        ticket: None,
        segments: Vec::new(),
    }
}

/// The page of a session from its card: its head, before its events.
fn page(card: &Card) -> SessionProjection {
    SessionProjection::new(SessionIdentity {
        id: SessionId(card.id.clone()),
        title: card.name.clone(),
        project: card.cwd.display().to_string(),
        account: String::new(),
        model: String::new(),
        host: String::new(),
        worktree: String::new(),
        journal: String::new(),
        permission: PermissionMode::Ask,
        started_at: card.started as i64,
    })
}
