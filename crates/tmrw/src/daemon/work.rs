//! The work in the daemon: one task per project reads its sources on a cadence (60 s while a
//! client is attached, 5 min otherwise, at once on demand), journals what changed and tells the
//! attached clients the deltas. The task of a project is the only writer of what it observes.
//! The daemon also keeps the last visit of each client, for the digest.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;
use tmrw_core::WorkEvent;
use tmrw_store::{Journal, ObservedTicket, TicketObservation};
use tmrw_work::{
    BacklogFile, GithubSource, Snapshot, Sync, Ticket, TicketRef, TicketSource, TicketState,
};
use tokio::sync::{Notify, broadcast};
use tokio::task::JoinHandle;

/// How often the sources are read while a client is attached, and when none is.
const ATTACHED_EVERY: Duration = Duration::from_secs(60);
const IDLE_EVERY: Duration = Duration::from_secs(300);

/// The tickets one journal page returns.
const PAGE: usize = 1000;

/// The synchronisation of the projects and the visits of the clients.
#[derive(Debug)]
pub(super) struct Work {
    journal: Option<PathBuf>,
    visits: Visits,
    projects: Mutex<HashMap<PathBuf, Project>>,
    events: broadcast::Sender<String>,
    attached: Arc<AtomicUsize>,
    /// The target date each source gives its objectives (a milestone's `due_on`), in seconds,
    /// by objective id.
    dues: Arc<Mutex<HashMap<String, i64>>>,
}

/// A state tmrw writes to the source `source` of a project: the synchronisation remembers it, so
/// that the source moving the ticket elsewhere afterwards is a conflict.
#[derive(Debug)]
struct Write {
    source: String,
    reference: TicketRef,
    state: TicketState,
    /// What proves the work of a ticket written delivered.
    proofs: Vec<tmrw_core::Proof>,
}

/// Why a box of the backlog is not checked when the write has nothing to prove the work.
const UNPROVED: &str =
    "not checked: no proof attached (commit, green verification, pull request or capture)";

impl Write {
    /// Why tmrw does not write it: a ticket delivered with no proof stays where it is.
    fn refusal(&self) -> Option<&'static str> {
        (self.state == TicketState::Delivered && self.proofs.is_empty()).then_some(UNPROVED)
    }
}

#[derive(Debug)]
struct Project {
    now: Arc<Notify>,
    writes: tokio::sync::mpsc::UnboundedSender<Write>,
    task: JoinHandle<()>,
    /// The id of its GitHub source, when it has one.
    github: Option<String>,
}

/// The last state the journal saw of a ticket of a watched project.
pub(super) struct WatchedTicket {
    pub(super) root: PathBuf,
    pub(super) row: ObservedTicket,
    /// The last session linked to it.
    pub(super) session: Option<String>,
}

impl Work {
    pub(super) fn new(journal: Option<PathBuf>, visits: PathBuf) -> Self {
        Self {
            journal,
            visits: Visits(visits),
            projects: Mutex::new(HashMap::new()),
            events: broadcast::channel(256).0,
            attached: Arc::new(AtomicUsize::new(0)),
            dues: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// The target date the source of the objective `id` gives it, in seconds.
    pub(super) fn due(&self, id: &str) -> Option<i64> {
        self.dues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .copied()
    }

    /// The deltas, as notification lines.
    pub(super) fn subscribe(&self) -> broadcast::Receiver<String> {
        self.events.subscribe()
    }

    /// The channel the notifications go out on.
    pub(super) fn sender(&self) -> broadcast::Sender<String> {
        self.events.clone()
    }

    /// A client is attached: the sources are read faster until it goes.
    pub(super) fn attach(&self) {
        self.attached.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn detach(&self) {
        self.attached.fetch_sub(1, Ordering::Relaxed);
    }

    /// Starts the task of the project at `root`, or reads it again at once if it runs.
    pub(super) fn watch(&self, root: PathBuf, github: Option<String>) -> Result<(), String> {
        let journal = self
            .journal
            .clone()
            .ok_or("the daemon has no journal to record the work in")?;
        let mut projects = self.lock();
        if let Some(project) = projects.get(&root) {
            project.now.notify_one();
            return Ok(());
        }
        let github = github.or_else(|| super::tickets_source(&root).github().map(str::to_owned));
        let now = Arc::new(Notify::new());
        let (writes, wanted) = tokio::sync::mpsc::unbounded_channel();
        let source = github.as_ref().map(|repo| format!("github:{repo}"));
        let task = tokio::spawn(
            Synchroniser {
                root: root.clone(),
                github,
                journal,
                events: self.events.clone(),
                attached: self.attached.clone(),
                now: now.clone(),
                dues: self.dues.clone(),
            }
            .run(wanted),
        );
        projects.insert(
            root,
            Project {
                now,
                writes,
                task,
                github: source,
            },
        );
        Ok(())
    }

    /// Moves the ticket `reference` of `source` (of the project at `root`) to `state` at the
    /// source; false when the project is not watched or the reference is not one.
    pub(super) fn write(
        &self,
        root: &Path,
        source: &str,
        reference: &str,
        state: TicketState,
        proofs: Vec<tmrw_core::Proof>,
    ) -> bool {
        let Some(reference) = TicketRef::parse(reference) else {
            return false;
        };
        self.lock().get(root).is_some_and(|project| {
            project
                .writes
                .send(Write {
                    source: source.to_owned(),
                    reference,
                    state,
                    proofs,
                })
                .is_ok()
        })
    }

    /// Watches `root` again with `github` as its only remote source, or stops watching it. The
    /// choice is written to `tickets.source` of the project, so it outlives the daemon.
    pub(super) fn connect(
        &self,
        root: PathBuf,
        github: Option<Option<String>>,
    ) -> Result<(), String> {
        let setting = super::tickets_source(&root);
        let wanted = match &github {
            Some(Some(repo)) => Some(tmrw_work::SourceSetting::Github(repo.clone()).value()),
            _ if setting.github().is_some() => Some(None),
            _ => None,
        };
        if let Some(value) = wanted {
            let dirs = tmrw_config::Dirs::from_env().map_err(|error| error.to_string())?;
            tmrw_config::SettingsStore::open(tmrw_config::Schema::builtin(), &root, dirs.config())
                .set_tickets_source(value.as_deref())
                .map_err(|error| error.to_string())?;
        }
        if let Some(project) = self.lock().remove(&root) {
            project.task.abort();
        }
        match github {
            Some(github) => self.watch(root, github),
            None => Ok(()),
        }
    }

    /// The source of tickets of `root` the page shows: its GitHub repository when it has one,
    /// else its backlog file when it is watched.
    pub(super) fn source(&self, root: &Path) -> (tmrw_web_types::TicketSource, Option<String>) {
        use tmrw_web_types::TicketSource as Shown;
        let projects = self.lock();
        let Some(project) = projects.get(root) else {
            return (Shown::None, None);
        };
        match project
            .github
            .as_deref()
            .and_then(|id| id.strip_prefix("github:"))
        {
            Some(repo) => (Shown::GithubIssues, Some(repo.to_owned())),
            None if super::backlog_of(root).is_some() => (Shown::BacklogFile, None),
            None => (Shown::None, None),
        }
    }

    /// The tickets of `roots`, each watched from now on: the last state the journal saw of
    /// each, from the backlog file of the project and its GitHub source.
    pub(super) fn tickets(&self, roots: &[PathBuf]) -> Vec<WatchedTicket> {
        for root in roots {
            let _ = self.watch(root.clone(), None);
        }
        let Some(journal) = self
            .journal
            .as_ref()
            .and_then(|path| Journal::open(path).ok())
        else {
            return Vec::new();
        };
        let projects = self.lock();
        let mut tickets = Vec::new();
        for root in roots {
            let backlog = super::backlog_of(root).map(|file| TicketSource::id(&file).to_owned());
            let github = projects
                .get(root)
                .and_then(|project| project.github.clone());
            for source in backlog.into_iter().chain(github) {
                for row in remembered(&journal, &source) {
                    let session = journal
                        .ticket_sessions(&source, &row.ticket.reference, PAGE)
                        .ok()
                        .and_then(|sessions| sessions.into_iter().last());
                    tickets.push(WatchedTicket {
                        root: root.clone(),
                        row,
                        session,
                    });
                }
            }
        }
        tickets
    }

    /// Reads the sources of `root`, or of every project, at once.
    pub(super) fn sync(&self, root: Option<&Path>) {
        for (path, project) in self.lock().iter() {
            if root.is_none_or(|root| root == path) {
                project.now.notify_one();
            }
        }
    }

    /// Records a visit of `client` and returns the one before it, in ms since the epoch.
    pub(super) fn visit(&self, client: &str) -> Option<i64> {
        self.visits.record(client)
    }

    /// What happened since `since` (ms since the epoch): the tickets by their last state (to
    /// decide, in progress, delivered) and what the sessions linked to them cost.
    pub(super) fn digest(&self, since: i64) -> serde_json::Value {
        let Some(journal) = self
            .journal
            .as_deref()
            .and_then(|path| Journal::open(path).ok())
        else {
            return json!({});
        };
        let mut last: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut after = 0;
        while let Ok(page) = journal.ticket_transitions(since, after, PAGE) {
            let Some(end) = page.last().map(|row| row.seq) else {
                break;
            };
            after = end;
            for row in page {
                let ticket = row.ticket;
                last.insert((ticket.source, ticket.reference), ticket.state);
            }
        }
        let count = |state: TicketState| {
            last.values()
                .filter(|name| name.as_str() == state.as_str())
                .count()
        };
        let sessions: Vec<String> = last
            .keys()
            .filter_map(|(source, reference)| journal.ticket_sessions(source, reference, PAGE).ok())
            .flatten()
            .collect();
        let cost = journal.sessions_cost(&sessions).unwrap_or_default();
        json!({
            "since": since,
            "to_decide": count(TicketState::Waiting),
            "in_progress": count(TicketState::Working),
            "delivered": count(TicketState::Delivered),
            "cost_micro_usd": cost.cost_micro_usd,
        })
    }

    pub(super) fn shutdown(&self) {
        for (_, project) in self.lock().drain() {
            project.task.abort();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Project>> {
        self.projects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The last visit of each client, in a file beside the daemon's lock.
#[derive(Debug)]
struct Visits(PathBuf);

impl Visits {
    fn record(&self, client: &str) -> Option<i64> {
        let mut visits: BTreeMap<String, i64> = std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let previous = visits.insert(client.to_owned(), now_ms());
        if let Ok(text) = serde_json::to_string(&visits) {
            let _ = std::fs::write(&self.0, text);
        }
        previous
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// What a source remembers between two readings.
#[derive(Default)]
struct Memory {
    sync: Sync,
    last: Vec<Ticket>,
    objectives: Option<Vec<String>>,
}

/// The task of one project.
struct Synchroniser {
    root: PathBuf,
    github: Option<String>,
    journal: PathBuf,
    events: broadcast::Sender<String>,
    attached: Arc<AtomicUsize>,
    now: Arc<Notify>,
    dues: Arc<Mutex<HashMap<String, i64>>>,
}

impl Synchroniser {
    async fn run(self, mut wanted: tokio::sync::mpsc::UnboundedReceiver<Write>) {
        let mut backlog = super::backlog_of(&self.root);
        if let (Some(file), Ok(journal)) = (backlog.as_mut(), Journal::open(&self.journal)) {
            let id = TicketSource::id(file).to_owned();
            file.remember(
                remembered(&journal, &id)
                    .iter()
                    .filter_map(ticket)
                    .collect(),
            );
        }
        let mut github = self.github.clone().map(GithubSource::new);
        let mut memories: HashMap<String, Memory> = HashMap::new();
        // The writes the policy asked a person about, by the id of their decision in the inbox.
        let mut asked: HashMap<String, Write> = HashMap::new();
        loop {
            for (write, approved) in self.answered(&mut asked) {
                if let (true, Some(remote)) = (approved, github.as_mut()) {
                    remote.approve_next();
                    self.apply(&mut backlog, &mut github, write, &mut memories, &mut asked)
                        .await;
                }
            }
            if let Some(source) = backlog.as_mut() {
                self.read(source, &mut memories).await;
            }
            if let Some(source) = github.as_mut() {
                self.read(source, &mut memories).await;
            }
            let every = if self.attached.load(Ordering::Relaxed) > 0 {
                ATTACHED_EVERY
            } else {
                IDLE_EVERY
            };
            tokio::select! {
                () = tokio::time::sleep(every) => {}
                () = self.now.notified() => {}
                Some(write) = wanted.recv() => {
                    self.apply(&mut backlog, &mut github, write, &mut memories, &mut asked)
                        .await;
                }
            }
        }
    }

    /// Moves a ticket at its source. A write the policy asks about goes to the inbox, and is
    /// done again once a person approves it.
    async fn apply(
        &self,
        backlog: &mut Option<BacklogFile>,
        github: &mut Option<GithubSource>,
        write: Write,
        memories: &mut HashMap<String, Memory>,
        asked: &mut HashMap<String, Write>,
    ) {
        // A box checked with nothing to prove the work stays unchecked, with the reason.
        if let Some(reason) = write.refusal() {
            let event = WorkEvent::SyncFailed {
                source: write.source,
                message: format!("{}: {reason}", write.reference),
            };
            let line = json!({ "jsonrpc": "2.0", "method": "work", "params": event });
            let _ = self.events.send(line.to_string());
            return;
        }
        let done = match (backlog, github) {
            (Some(file), _) if TicketSource::id(file) == write.source => {
                file.set_state(&write.reference, write.state).await
            }
            (_, Some(remote)) if TicketSource::id(remote) == write.source => {
                remote.set_state(&write.reference, write.state).await
            }
            _ => return,
        };
        let event = match done {
            Ok(()) => {
                memories
                    .entry(write.source.clone())
                    .or_default()
                    .sync
                    .wrote(write.reference, write.state);
                return;
            }
            Err(tmrw_work::Error::Approval(reason)) => {
                let entry = approval_question(&self.root, &write, &reason);
                match Journal::open(&self.journal).and_then(|j| j.record_inbox(&entry)) {
                    Ok(()) => {
                        asked.insert(entry.id, write);
                        return;
                    }
                    Err(error) => WorkEvent::SyncFailed {
                        source: write.source,
                        message: error.to_string(),
                    },
                }
            }
            Err(error) => WorkEvent::SyncFailed {
                source: write.source,
                message: error.to_string(),
            },
        };
        let line = json!({ "jsonrpc": "2.0", "method": "work", "params": event });
        let _ = self.events.send(line.to_string());
    }

    /// The asked writes a person answered, each with whether it was approved.
    fn answered(&self, asked: &mut HashMap<String, Write>) -> Vec<(Write, bool)> {
        if asked.is_empty() {
            return Vec::new();
        }
        let Ok(journal) = Journal::open(&self.journal) else {
            return Vec::new();
        };
        let decided: Vec<(String, bool)> = asked
            .keys()
            .filter_map(|id| {
                let entry = journal.inbox_entry(id).ok()??;
                Some((id.clone(), approved(&entry)?))
            })
            .collect();
        decided
            .into_iter()
            .filter_map(|(id, yes)| Some((asked.remove(&id)?, yes)))
            .collect()
    }

    async fn read(&self, source: &mut impl TicketSource, memories: &mut HashMap<String, Memory>) {
        let id = source.id().to_owned();
        let events = match source.snapshot().await {
            Ok(snapshot) => {
                let project = self.root.display().to_string();
                let mut dues = self
                    .dues
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for objective in snapshot.objectives() {
                    let key = super::objectives::id(&project, objective.name());
                    match objective.due() {
                        Some(at_ms) => dues.insert(key, at_ms / 1000),
                        None => dues.remove(&key),
                    };
                }
                drop(dues);
                let memory = memories.entry(id.clone()).or_default();
                record(&self.journal, &id, &snapshot, memory).unwrap_or_else(|message| {
                    vec![WorkEvent::SyncFailed {
                        source: id,
                        message,
                    }]
                })
            }
            Err(error) => vec![WorkEvent::SyncFailed {
                source: id,
                message: error.to_string(),
            }],
        };
        for event in events {
            let line = json!({ "jsonrpc": "2.0", "method": "work", "params": event });
            let _ = self.events.send(line.to_string());
        }
    }
}

/// Journals what changed in `snapshot` and returns the deltas.
fn record(
    path: &Path,
    source: &str,
    snapshot: &Snapshot,
    memory: &mut Memory,
) -> Result<Vec<WorkEvent>, String> {
    let journal = Journal::open(path).map_err(|error| error.to_string())?;
    let stored: HashMap<String, TicketObservation> = remembered(&journal, source)
        .into_iter()
        .map(|row| (row.ticket.reference.clone(), row.ticket))
        .collect();
    let changes = memory.sync.compare(snapshot, &memory.last);
    let mut events = Vec::new();
    for conflict in changes.conflicts {
        // The source has the last word; the person is told in the inbox what tmrw's write lost.
        let notice = format!(
            "Ticket {} \"{}\" changed at the source after tmrw wrote it: tmrw wrote {}, the \
             source shows {}. The source wins.",
            conflict.reference,
            conflict.title,
            conflict.written.as_str(),
            conflict.seen.as_str()
        );
        journal
            .record_inbox(&conflict_notice(source, &notice))
            .map_err(|error| error.to_string())?;
        events.push(WorkEvent::TicketConflict {
            source: source.to_owned(),
            reference: conflict.reference.to_string(),
            title: conflict.title,
            written: conflict.written.as_str().to_owned(),
            seen: conflict.seen.as_str().to_owned(),
        });
    }
    for ticket in changes.observed {
        let seen = observation(source, &ticket);
        let before = stored.get(&seen.reference);
        if before == Some(&seen) {
            continue;
        }
        journal
            .record_ticket_observation(&seen)
            .map_err(|error| error.to_string())?;
        events.push(WorkEvent::TicketChanged {
            source: source.to_owned(),
            reference: seen.reference,
            title: seen.title,
            state: seen.state,
            previous: before.map(|before| before.state.clone()),
        });
    }
    let objectives: Vec<String> = snapshot
        .objectives()
        .iter()
        .map(|objective| objective.name().to_owned())
        .collect();
    if memory
        .objectives
        .as_ref()
        .is_some_and(|before| *before != objectives)
    {
        events.push(WorkEvent::ObjectivesChanged {
            source: source.to_owned(),
            objectives: objectives.clone(),
        });
    }
    memory.objectives = Some(objectives);
    memory.last = snapshot.tickets().to_vec();
    Ok(events)
}

/// The choice of the inbox that lets an asked write of an issue go.
const APPROVE: &str = "Approuver";
const REFUSE: &str = "Refuser";

/// The decision of the inbox that asks a person about `write`, which the policy did not let go
/// by itself (an issue of a public repository closed or reopened).
fn approval_question(root: &Path, write: &Write, reason: &str) -> tmrw_core::InboxEntry {
    let now = now_ms();
    let action = match write.state {
        TicketState::Delivered => "Fermer",
        _ => "Rouvrir ou modifier",
    };
    tmrw_core::InboxEntry {
        id: crate::session::uuid(),
        session: tmrw_core::SessionId(String::new()),
        project: root.display().to_string(),
        kind: tmrw_core::InboxKind::Framing,
        question: json!({
            "title": format!("{action} l'issue {} de {} ?", write.reference, write.source),
            "text": reason,
            "options": [APPROVE, REFUSE],
        }),
        recommendation: Some(json!(APPROVE)),
        reversible: true,
        due_at: None,
        state: tmrw_core::InboxState::Pending,
        answer: None,
        settled_by: None,
        created_at: now,
        updated_at: now,
    }
}

/// Whether a person approved the write `entry` asks about; `None` while it waits.
fn approved(entry: &tmrw_core::InboxEntry) -> Option<bool> {
    matches!(
        entry.state,
        tmrw_core::InboxState::Settled | tmrw_core::InboxState::Applied
    )
    .then(|| {
        entry
            .answer
            .as_ref()
            .and_then(|answer| answer["choice"].as_str())
            == Some(APPROVE)
    })
}

/// The notice of the inbox that tells a conflict of `source`.
fn conflict_notice(source: &str, notice: &str) -> tmrw_core::InboxEntry {
    let now = now_ms();
    tmrw_core::InboxEntry {
        id: crate::session::uuid(),
        session: tmrw_core::SessionId(String::new()),
        project: source.to_owned(),
        kind: tmrw_core::InboxKind::Notice,
        question: json!({ "notice": notice }),
        recommendation: None,
        reversible: true,
        due_at: None,
        state: tmrw_core::InboxState::Pending,
        answer: None,
        settled_by: None,
        created_at: now,
        updated_at: now,
    }
}

fn observation(source: &str, ticket: &Ticket) -> TicketObservation {
    TicketObservation {
        source: source.to_owned(),
        reference: ticket.reference().to_string(),
        title: ticket.title().to_owned(),
        state: ticket.state().as_str().to_owned(),
        objective: ticket.objective().map(str::to_owned),
        parent: ticket.parent().map(ToString::to_string),
        labels: ticket.labels().to_vec(),
        assignee: ticket.assignee().map(str::to_owned),
        url: ticket.url().map(str::to_owned),
        source_updated_at: None,
    }
}

/// The last state the journal saw of each ticket of `source`.
fn remembered(journal: &Journal, source: &str) -> Vec<ObservedTicket> {
    let mut all = Vec::new();
    let mut after: Option<String> = None;
    while let Ok(page) = journal.latest_tickets(source, after.as_deref(), PAGE) {
        let Some(last) = page.last() else { break };
        after = Some(last.ticket.reference.clone());
        let full = page.len() == PAGE;
        all.extend(page);
        if !full {
            break;
        }
    }
    all
}

/// A ticket of the journal, as the source gave it, for the backlog to match edited lines against.
fn ticket(row: &ObservedTicket) -> Option<Ticket> {
    let observed = &row.ticket;
    let mut ticket = Ticket::new(
        TicketRef::parse(&observed.reference)?,
        observed.title.clone(),
        TicketState::parse(&observed.state)?,
    );
    if let Some(objective) = &observed.objective {
        ticket = ticket.in_objective(objective.clone());
    }
    Some(ticket)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_delivered_without_proof_is_not_checked() {
        let write = |state, proofs| Write {
            source: "backlog:/p/docs/backlog.md".to_owned(),
            reference: TicketRef::issue(1),
            state,
            proofs,
        };
        assert_eq!(
            write(TicketState::Delivered, vec![]).refusal(),
            Some(UNPROVED)
        );
        let commit = tmrw_core::Proof::Commit {
            sha: "1a2b3c4".into(),
            repo: None,
        };
        assert_eq!(write(TicketState::Delivered, vec![commit]).refusal(), None);
        assert_eq!(write(TicketState::Working, vec![]).refusal(), None);
    }

    #[test]
    fn an_issue_write_the_policy_asks_about_waits_for_a_person_in_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.db")).unwrap();
        let write = Write {
            source: "github:me/project".to_owned(),
            reference: TicketRef::issue(12),
            state: TicketState::Delivered,
            proofs: vec![tmrw_core::Proof::PullRequest {
                url: "https://github.com/me/project/pull/3".into(),
                state: "merged".into(),
            }],
        };
        let entry = approval_question(dir.path(), &write, "public repository");
        journal.record_inbox(&entry).unwrap();
        let stored = journal.inbox_entry(&entry.id).unwrap().unwrap();
        assert_eq!(stored.kind, tmrw_core::InboxKind::Framing);
        assert_eq!(stored.question["options"], json!([APPROVE, REFUSE]));
        assert_eq!(approved(&stored), None, "it waits for a person");
        let settled = |choice: &str| tmrw_core::InboxEntry {
            state: tmrw_core::InboxState::Settled,
            answer: Some(json!({ "choice": choice })),
            ..stored.clone()
        };
        assert_eq!(approved(&settled(APPROVE)), Some(true));
        assert_eq!(approved(&settled(REFUSE)), Some(false));
    }

    #[test]
    fn a_ticket_the_source_moved_after_tmrw_wrote_it_is_told_in_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.db");
        let mut memory = Memory::default();
        memory.sync.wrote(TicketRef::issue(7), TicketState::Working);
        let closed = Ticket::new(TicketRef::issue(7), "Router", TicketState::Delivered);
        let snapshot = Snapshot::new(Vec::new(), vec![closed]);
        let events = record(&path, "github:o/r", &snapshot, &mut memory).unwrap();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, WorkEvent::TicketConflict { .. }))
        );
        let pending = Journal::open(&path)
            .unwrap()
            .inbox_pending(0, 10)
            .unwrap()
            .entries;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].kind, tmrw_core::InboxKind::Notice);
        let notice = pending[0].question["notice"].as_str().unwrap();
        assert!(
            notice.contains("#7") && notice.contains("delivered"),
            "{notice}"
        );
        let again = record(&path, "github:o/r", &snapshot, &mut memory).unwrap();
        assert!(again.is_empty(), "told once");
    }

    #[tokio::test]
    async fn the_tickets_of_a_project_come_from_its_backlog_once_watched() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(
            root.join(BacklogFile::DEFAULT),
            "## Objectif\n\n- [ ] Écrire le test\n- [x] Livrer\n",
        )
        .unwrap();
        let work = Work::new(
            Some(dir.path().join("journal.db")),
            dir.path().join("visits"),
        );
        let mut tickets = work.tickets(std::slice::from_ref(&root));
        for _ in 0..100 {
            if tickets.len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            tickets = work.tickets(std::slice::from_ref(&root));
        }
        let mut titles: Vec<(&str, &str)> = tickets
            .iter()
            .map(|ticket| {
                (
                    ticket.row.ticket.title.as_str(),
                    ticket.row.ticket.state.as_str(),
                )
            })
            .collect();
        titles.sort_unstable();
        assert_eq!(
            titles,
            [("Livrer", "delivered"), ("Écrire le test", "todo")]
        );
        assert!(tickets.iter().all(|ticket| ticket.root == root));
        let shown = |work: &Work| work.source(&root).0;
        assert_eq!(shown(&work), tmrw_web_types::TicketSource::BacklogFile);
        work.connect(root.clone(), Some(Some("me/project".to_owned())))
            .unwrap();
        assert_eq!(
            work.source(&root),
            (
                tmrw_web_types::TicketSource::GithubIssues,
                Some("me/project".to_owned())
            )
        );
        let restarted = Work::new(
            Some(dir.path().join("journal.db")),
            dir.path().join("visits"),
        );
        restarted.watch(root.clone(), None).unwrap();
        assert_eq!(
            restarted.source(&root).0,
            tmrw_web_types::TicketSource::GithubIssues,
            "the connected source outlives the daemon"
        );
        restarted.shutdown();
        work.connect(root.clone(), None).unwrap();
        assert_eq!(shown(&work), tmrw_web_types::TicketSource::None);
        assert_eq!(
            super::super::tickets_source(&root),
            tmrw_work::SourceSetting::Backlog(None)
        );
        work.shutdown();
    }
}
