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
    Autonomy, Change, Command, Decision, DecisionKind, Delta, Detail, DetailDelta, Host, PeriodId,
    PeriodSummary, PermissionMode, Project, Question, QuietHours, Reply, Routine, Session,
    SessionDetail, SessionState, Settings, Signal, Snapshot, TicketSource,
};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

use super::jobs::{Card, JobState, Jobs, Launch};
use super::protocol::RpcError;
use super::routines::Routines;
use super::terminals::TerminalHost;
use super::work::Work;

/// Deltas of the Vue kept for a client that comes back with its `seq`.
const KEPT: usize = 512;
/// How long a decision put aside stays out of the page.
const SNOOZE: std::time::Duration = std::time::Duration::from_secs(3600);
/// Room of the live feeds; a client further behind starts over from a snapshot.
const LIVE: usize = 256;
/// The name of the web in the daemon's visits, and the length of a day in seconds.
const WEB_CLIENT: &str = "web";
const DAY: i64 = 86_400;
/// How often the Vue reads again the sessions this machine started on hosts.
const AWAY_BEAT: std::time::Duration = std::time::Duration::from_secs(10);
/// Items of the feed a period shows.
const FEED: u32 = 7;

/// Binds the server and serves it, with the task that follows the cards; `None` when the port is
/// taken or the user file is invalid, which the log says.
pub async fn start(
    jobs: Arc<Jobs>,
    routines: Arc<Routines>,
    work: Arc<Work>,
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
    let backend = Arc::new(DaemonBackend::new(
        jobs,
        routines,
        work,
        dirs.data(),
        journal,
    ));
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
    let _inbox = tokio::spawn(backend.clone().follow_inbox());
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
    /// The tickets journaled by the projects, for the summaries of the periods.
    work: Arc<Work>,
    terminals: Arc<TerminalHost>,
    data: PathBuf,
    /// Where `Artifact` keeps its pages; `None` without a journal.
    shelf: Option<Arc<dyn tmrw_tools::ArtifactShelf>>,
    vue: Mutex<Vue>,
    live: broadcast::Sender<Delta>,
    /// The pages of the sessions heard since the daemon started.
    pages: Mutex<HashMap<String, Page>>,
    /// The sessions waiting for a place of agent.
    queue: super::queue::SessionQueue,
    /// The inbox of the journal: what the sessions parked (budgets, escalations, notices), shown
    /// as decisions of the Vue and settled from the page.
    inbox: Option<tmrw_core::Inbox>,
}

/// A session page: its projection, the deltas kept for a client that comes back, the live feed.
struct Page {
    projection: SessionProjection,
    kept: VecDeque<DetailDelta>,
    live: broadcast::Sender<DetailDelta>,
}

impl Page {
    fn new(card: &Card, journal: &Path) -> Self {
        Self::new_from(page(card, journal))
    }

    fn new_from(projection: SessionProjection) -> Self {
        Self {
            projection,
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
        work: Arc<Work>,
        data: &Path,
        journal: Option<PathBuf>,
    ) -> Self {
        let inbox = journal
            .as_ref()
            .and_then(|journal| tmrw_store::Writer::start(journal).ok())
            .map(|writer| tmrw_core::Inbox::new(Arc::new(writer)));
        Self {
            jobs,
            routines,
            work,
            terminals: Arc::new(TerminalHost::new()),
            data: data.to_owned(),
            shelf: journal.map(|journal| {
                Arc::new(crate::artifacts::JournalShelf::new(journal, String::new()))
                    as Arc<dyn tmrw_tools::ArtifactShelf>
            }),
            inbox,
            vue: Mutex::new(Vue::default()),
            live: broadcast::channel(LIVE).0,
            pages: Mutex::default(),
            queue: super::queue::SessionQueue::new(session_cap()),
        }
    }

    /// The sessions that take a place of agent: those that start, work or wait for an answer.
    fn running(&self) -> usize {
        self.jobs
            .list()
            .iter()
            .filter(|card| {
                matches!(
                    card.state,
                    JobState::Starting | JobState::Working | JobState::Waiting
                )
            })
            .count()
    }

    /// The folders the sessions running are in.
    fn running_cwds(&self) -> Vec<PathBuf> {
        self.jobs
            .list()
            .into_iter()
            .filter(|card| {
                matches!(
                    card.state,
                    JobState::Starting | JobState::Working | JobState::Waiting
                )
            })
            .map(|card| card.cwd)
            .collect()
    }

    /// Whether the project or the group of `project` has a place left for one more session.
    fn share_has_room(&self, project: &Path) -> bool {
        share_of(&self.data, project)
            .is_none_or(|share| share.has_room(self.running_cwds().iter().map(PathBuf::as_path)))
    }

    /// Starts the sessions of the queue while places are free.
    fn drain(&self) {
        while let Some(queued) = self.queue.next(self.running(), |queued| {
            self.share_has_room(Path::new(&queued.project))
        }) {
            if let Err(error) = self.launch(queued) {
                tracing::warn!("a queued session did not start: {error}");
            }
        }
    }

    /// The person takes the third rung of an escalation: the ticket's next session runs on the
    /// strong model and reads the brief with what the person added; without a ticket, the
    /// session itself starts again on that model and is told.
    async fn hand_off(
        &self,
        entry: &tmrw_core::InboxEntry,
        note: Option<&str>,
    ) -> Result<(), Rejected> {
        let question = &entry.question;
        let model = question["model"].as_str().map(str::to_owned);
        let mut text = question["brief"].as_str().unwrap_or_default().to_owned();
        if let Some(note) = note.filter(|note| !note.trim().is_empty()) {
            text.push_str(&format!("\nThe person adds: {note}\n"));
        }
        if let Some(ticket) = question["ticket"].as_str() {
            return super::consignes::Consignes::new(&self.data)
                .put(ticket, super::consignes::Consigne { model, text })
                .map_err(Rejected::new);
        }
        let session = &entry.session.0;
        if let Some(model) = model {
            self.jobs
                .relaunch_with(
                    session,
                    std::env::current_exe().unwrap_or_default(),
                    "model",
                    &model,
                )
                .await
                .map_err(refused)?;
        }
        self.jobs.reply(session, &text).await.map_err(refused)
    }

    /// Settles the plan B decision `entry` and every other one still pending with the option the
    /// person picked, then moves each parked session where the answer says: the API key account,
    /// or the model of another provider, which takes the conversation over compacted.
    async fn plan_b(
        &self,
        inbox: &tmrw_core::Inbox,
        entry: &tmrw_core::InboxEntry,
        picked: Option<&str>,
    ) -> Result<(), Rejected> {
        let answer = super::plan_b::answer(&entry.question, entry.recommendation.as_ref(), picked);
        let journal = self.data.join("journal.db");
        let pending = tokio::task::spawn_blocking(move || {
            tmrw_store::Journal::open(journal)
                .and_then(|journal| journal.inbox_pending(0, INBOX_SHOWN))
                .map(|page| page.entries)
                .unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        let mut parked: Vec<tmrw_core::InboxEntry> = pending
            .into_iter()
            .filter(|other| other.kind == tmrw_core::InboxKind::PlanB && other.id != entry.id)
            .collect();
        parked.insert(0, entry.clone());
        let key = super::plan_b::api_key_account();
        for decision in parked {
            let notice = tmrw_core::plan_b_notice(&decision.id, Some(&answer));
            let session = decision.session.0.clone();
            match super::plan_b::switch(&answer, key.as_deref(), &notice) {
                Some(switch) => {
                    inbox
                        .settle(&decision.id, answer.clone(), tmrw_core::SettledBy::Person)
                        .await
                        .map_err(Rejected::new)?;
                    if self
                        .jobs
                        .relaunch_with(
                            &session,
                            std::env::current_exe().unwrap_or_default(),
                            switch.flag,
                            &switch.value,
                        )
                        .await
                        .is_ok()
                    {
                        for text in &switch.typed {
                            let _ = self.jobs.reply(&session, text).await;
                        }
                    }
                }
                None => {
                    let decide = tmrw_core::Command::Decide {
                        id: decision.id.clone(),
                        answer: answer.clone(),
                    };
                    if !self.jobs.command(&session, &decide) {
                        inbox
                            .settle(&decision.id, answer.clone(), tmrw_core::SettledBy::Person)
                            .await
                            .map_err(Rejected::new)?;
                    }
                }
            }
            let deltas = self
                .vue()
                .decide_one_less(&format!("{INBOX}/{}", decision.id));
            for delta in deltas {
                let _ = self.live.send(delta);
            }
        }
        Ok(())
    }

    /// Puts the entries the inbox holds in the Vue, until the daemon ends.
    async fn follow_inbox(self: Arc<Self>) {
        loop {
            let journal = self.data.join("journal.db");
            let entries = tokio::task::spawn_blocking(move || {
                tmrw_store::Journal::open(journal)
                    .and_then(|journal| journal.inbox_pending(0, INBOX_SHOWN))
                    .map(|page| page.entries)
                    .unwrap_or_default()
            })
            .await
            .unwrap_or_default();
            let decisions = entries.iter().filter_map(inbox_decision).collect();
            let deltas = self.vue().decide(INBOX, decisions);
            for delta in deltas {
                let _ = self.live.send(delta);
            }
            tokio::time::sleep(INBOX_EVERY).await;
        }
    }

    /// Settles the entry `id` of the inbox with the choice and the note of the person.
    async fn settle(
        &self,
        id: &str,
        choice: Option<String>,
        note: Option<String>,
    ) -> Result<(), Rejected> {
        let inbox = self
            .inbox
            .as_ref()
            .ok_or_else(|| Rejected::new("the daemon has no journal for its inbox"))?;
        let journal = self.data.join("journal.db");
        let wanted = id.to_owned();
        let entry = tokio::task::spawn_blocking(move || {
            tmrw_store::Journal::open(journal).and_then(|journal| journal.inbox_entry(&wanted))
        })
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .ok_or_else(|| Rejected::new("no such decision"))?;
        if entry.kind == tmrw_core::InboxKind::Escalation && choice.as_deref() != Some(LEAVE) {
            self.hand_off(&entry, note.as_deref()).await?;
        }
        if entry.kind == tmrw_core::InboxKind::PlanB {
            return self.plan_b(inbox, &entry, choice.as_deref()).await;
        }
        // A failed pull request of a set: once answered, the set reads it again and merges.
        if let Some(ticket) = entry.question["pr_set"].as_str() {
            let sets = super::pr_set::PrSets::new(&self.data);
            if let Some(mut set) = sets.get(ticket) {
                set.retry();
                sets.put(&set);
            }
        }
        let answer = inbox_answer(&entry, choice, note);
        // A session that runs here settles it itself and gets the answer back.
        let decide = tmrw_core::Command::Decide {
            id: id.to_owned(),
            answer: answer.clone(),
        };
        if self.jobs.command(&entry.session.0, &decide) {
            let deltas = self.vue().decide_one_less(&format!("{INBOX}/{id}"));
            for delta in deltas {
                let _ = self.live.send(delta);
            }
            return Ok(());
        }
        match inbox.settle(id, answer, tmrw_core::SettledBy::Person).await {
            Ok(Some(_)) => {
                let deltas = self.vue().decide_one_less(&format!("{INBOX}/{id}"));
                for delta in deltas {
                    let _ = self.live.send(delta);
                }
                Ok(())
            }
            Ok(None) => Err(Rejected::new("the decision was already settled")),
            Err(error) => Err(Rejected::new(error)),
        }
    }

    /// Today, since the previous visit of the web (after an absence), the week and the month:
    /// what the tickets delivered there, from the work's digest.
    fn periods(&self) -> Vec<PeriodSummary> {
        let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
        let to = now.timestamp().as_second();
        let midnight = now
            .start_of_day()
            .map_or(to - to % DAY, |day| day.timestamp().as_second());
        let visit = self.work.visit(WEB_CLIENT).map(|ms| ms / 1000);
        let journal = tmrw_store::Journal::open(self.data.join("journal.db")).ok();
        [
            Some((PeriodId::Today, midnight)),
            visit.map(|from| (PeriodId::SinceVisit, from)),
            Some((PeriodId::Week, to - 7 * DAY)),
            Some((PeriodId::Month, to - 30 * DAY)),
        ]
        .into_iter()
        .flatten()
        .map(|(id, from)| {
            let digest = self.work.digest(from * 1000);
            let delivered = digest["delivered"].as_u64().unwrap_or(0);
            let cost = journal
                .as_ref()
                .and_then(|journal| journal.cost_since(from * 1000).ok())
                .unwrap_or_default();
            PeriodSummary {
                id,
                from,
                to,
                delivered: u32::try_from(delivered).unwrap_or(u32::MAX),
                repaired: 0,
                quota_pct: 0,
                agent_secs: 0,
                delivered_trend: Vec::new(),
                agents_trend: Vec::new(),
                quota_trend: Vec::new(),
                feed_len: FEED,
                cost_micro_usd: cost.cost_micro_usd,
                cache_hit_pct: cost
                    .cache_hit_rate()
                    .map(|rate| (rate * 100.0).round() as u32),
            }
        })
        .collect()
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
                    .or_insert_with(|| Page::new(&card, &self.data.join("journal.db")))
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
            if deltas.is_empty() {
                return;
            }
            page.take(deltas);
            let decisions = decisions(id, &page.projection, now as i64);
            drop(pages);
            let deltas = self.vue().decide(id, decisions);
            for delta in deltas {
                let _ = self.live.send(delta);
            }
        }
    }

    /// Answers the request a decision of the Vue stands for, in its session.
    fn resolve(
        &self,
        id: &str,
        choice: Option<String>,
        note: Option<String>,
    ) -> Result<(), Rejected> {
        let (session, request) = id
            .split_once('/')
            .ok_or_else(|| Rejected::new("no such decision"))?;
        let answer = {
            let pages = self.pages();
            let page = pages
                .get(session)
                .ok_or_else(|| Rejected::new("no such decision"))?;
            if let Some(ask) = page.projection.asks().iter().find(|ask| ask.id == request) {
                let replies = ask
                    .questions
                    .iter()
                    .filter_map(|question| {
                        let picked = choice
                            .clone()
                            .or_else(|| question.options.first().map(|o| o.label.clone()))?;
                        Some((
                            question.question.clone(),
                            tmrw_tools::Reply::Picked(vec![picked]),
                        ))
                    })
                    .collect();
                tmrw_tools::Answer::Replied {
                    replies,
                    notes: std::collections::BTreeMap::new(),
                }
            } else if page
                .projection
                .permissions()
                .iter()
                .any(|p| p.id == request)
            {
                match note.filter(|note| !note.trim().is_empty()) {
                    Some(instruction) => tmrw_tools::Answer::Deny {
                        instruction: Some(instruction),
                    },
                    None if choice.as_deref() == Some("deny") => {
                        tmrw_tools::Answer::Deny { instruction: None }
                    }
                    None => tmrw_tools::Answer::Allow,
                }
            } else {
                return Err(Rejected::new("the decision was already settled"));
            }
        };
        let command = tmrw_core::Command::Permission {
            id: request.to_owned(),
            answer,
        };
        if self.jobs.command(session, &command) {
            Ok(())
        } else {
            Err(Rejected::new("the session is not connected"))
        }
    }

    fn vue(&self) -> MutexGuard<'_, Vue> {
        self.vue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Turns each change of the cards into deltas of the Vue, until the daemon ends.
    async fn follow_cards(self: Arc<Self>) {
        let mut changes = self.jobs.changes();
        loop {
            self.drain();
            self.sync();
            // The sessions on hosts change without a card here: the desk looks at them on a beat.
            tokio::select! {
                changed = changes.changed() => if changed.is_err() {
                    break;
                },
                () = tokio::time::sleep(AWAY_BEAT) => {}
            }
        }
        self.terminals.shutdown();
    }

    /// Puts the Vue in line with the cards and the routines, and sends the deltas it took.
    fn sync(&self) {
        let cards = self.jobs.list();
        self.pages()
            .retain(|id, _| cards.iter().any(|card| &card.id == id));
        let added = super::projects::ProjectList::new(&self.data).paths();
        let queued = self.queue.list();
        let away: Vec<Session> = super::routing::AwayFile::of(&self.data)
            .load()
            .iter()
            .map(away_row)
            .collect();
        let deltas = self
            .vue()
            .refresh(&cards, &queued, &away, self.routines.listing(), &added);
        for delta in deltas {
            let _ = self.live.send(delta);
        }
    }

    /// Changes the registry of the projects, then the Vue.
    fn registry_change(
        &self,
        change: impl FnOnce(
            &mut crate::projects::Registry,
            &crate::projects::Folders,
        ) -> Result<(), String>,
    ) -> Result<Option<Reply>, Rejected> {
        super::projects::ProjectList::new(&self.data)
            .registry()
            .update(change)
            .map_err(Rejected::new)?;
        self.sync();
        Ok(None)
    }

    fn routine(&self, id: &str, op: &str) -> Result<Option<Reply>, Rejected> {
        self.routines.act(id, op).map_err(Rejected::new)?;
        self.sync();
        Ok(None)
    }

    /// The settings of the user and of the projects of the Vue; `None` without a home.
    fn settings_page(&self) -> Option<super::settings_page::SettingsPage> {
        let dirs = tmrw_config::Dirs::from_env().ok()?;
        let projects = self.vue().projects.keys().cloned().collect();
        Some(super::settings_page::SettingsPage::new(
            dirs.config().to_path_buf(),
            self.data.clone(),
            projects,
        ))
    }

    fn extensions_page(&self) -> Result<super::extensions::ExtensionsPage, Rejected> {
        let dirs = tmrw_config::Dirs::from_env()
            .map_err(|_| Rejected::new("there is no folder of tmrw for the extensions"))?;
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".claude")))
            .ok_or_else(|| Rejected::new("neither HOME nor CLAUDE_CONFIG_DIR is set"))?;
        Ok(super::extensions::ExtensionsPage::new(
            dirs.config().to_path_buf(),
            claude,
            home,
        ))
    }

    /// The open pull request `number` of one of the projects.
    async fn open_pr(&self, number: u32) -> Result<tmrw_web_types::PullRequest, Rejected> {
        self.pull_requests()
            .await
            .map(|prs| prs.items)
            .unwrap_or_default()
            .into_iter()
            .find(|pr| pr.number == number)
            .ok_or_else(|| Rejected::new(format!("no open pull request #{number}")))
    }

    /// The folders the backlog pilots follow: the projects of the daemon.
    fn piloted_roots(&self) -> Vec<String> {
        super::projects::ProjectList::new(&self.data).paths()
    }

    /// `project` when the daemon pilots it.
    fn piloted_project(&self, project: &str) -> Result<(), Rejected> {
        if self.piloted_roots().iter().any(|root| root == project) {
            return Ok(());
        }
        Err(Rejected::new(format!(
            "{project} is not a project of the daemon: add it to pilot its backlog"
        )))
    }

    fn modes(&self) -> super::autopilot::ModesFile {
        super::autopilot::ModesFile::new(&self.data)
    }

    /// The objectives with the mode of the pilot: it follows those of the folder the daemon runs
    /// in only, the others are by hand.
    fn piloted(
        &self,
        mut objectives: Vec<tmrw_web_types::Objective>,
    ) -> Vec<tmrw_web_types::Objective> {
        let modes = self.modes().load();
        let roots = self.piloted_roots();
        for objective in &mut objectives {
            objective.autopilot = if roots.contains(&objective.project) {
                modes.mode(&objective.id)
            } else {
                tmrw_web_types::Autopilot::Manual
            };
        }
        objectives
            .into_iter()
            .map(|objective| {
                // The date the person set wins over the milestone's.
                let target = modes
                    .target(&objective.id)
                    .or_else(|| self.work.due(&objective.id));
                let piloted = roots.contains(&objective.project);
                let stop = modes.stop(&objective.project).map(str::to_owned);
                let mut objective = super::objectives::aimed(objective, target, piloted);
                if piloted && stop.is_some() {
                    objective.reason = stop;
                }
                objective
            })
            .collect()
    }

    /// The tickets of the projects, as the page shows them.
    fn web_tickets(&self) -> Vec<tmrw_web_types::Ticket> {
        let roots: Vec<PathBuf> = self.vue().projects.keys().map(PathBuf::from).collect();
        self.work
            .tickets(&roots)
            .into_iter()
            .filter_map(web_ticket)
            .map(|ticket| with_set(ticket, &self.data, &super::pr_set::PrSets::new(&self.data)))
            .collect()
    }

    /// `SetTicketRepos`: the repositories of the group the ticket touches, before its work starts.
    fn set_ticket_repos(&self, id: &str, repos: Vec<String>) -> Result<(), Rejected> {
        let ticket = self
            .web_tickets()
            .into_iter()
            .find(|ticket| ticket.id == id)
            .ok_or_else(|| Rejected::new(format!("no ticket {id}")))?;
        let group: Vec<PathBuf> = ticket.group_repos.iter().map(PathBuf::from).collect();
        let repos = repos.into_iter().map(PathBuf::from).collect();
        super::pr_set::PrSets::new(&self.data)
            .choose(id, &ticket.title, &group, repos)
            .map_err(Rejected::new)
    }

    /// `GiveToAgent`: a session starts on the ticket, in its project, linked to it in the journal.
    async fn give_to_agent(&self, id: &str) -> Result<Reply, Rejected> {
        let roots: Vec<PathBuf> = self.vue().projects.keys().map(PathBuf::from).collect();
        let watched = self
            .work
            .tickets(&roots)
            .into_iter()
            .find(|watched| {
                format!(
                    "{} {}",
                    watched.row.ticket.source, watched.row.ticket.reference
                ) == id
            })
            .ok_or_else(|| Rejected::new(format!("no ticket {id}")))?;
        let ticket = &watched.row.ticket;
        let mut text = format!("Work on ticket {}: {}", ticket.reference, ticket.title);
        if let Some(url) = &ticket.url {
            text.push_str(&format!("\n{url}"));
        }
        // A ticket of a group works in the group's folder, on one branch per repository it
        // touches; the delivery opens one pull request per repository, followed as a set.
        let id = format!("{} {}", ticket.source, ticket.reference);
        let mut set = crate::projects::SessionGroup::of(&self.data, &watched.root).map(|group| {
            let sets = super::pr_set::PrSets::new(&self.data);
            let set = sets.get(&id).unwrap_or_else(|| {
                let repos = super::pr_set::deduce(&ticket.title, &ticket.labels, group.paths());
                super::pr_set::PrSet::new(&id, &ticket.title, repos)
            });
            let folder = group
                .folder()
                .map_or_else(|| watched.root.clone(), Path::to_path_buf);
            (sets, set, folder)
        });
        let mut args = Vec::new();
        let cwd = match &mut set {
            Some((sets, set, folder)) => {
                set.start().await.map_err(Rejected::new)?;
                sets.put(set);
                let mut repos = Vec::new();
                for member in set.members() {
                    args.extend([
                        "--add-dir".to_owned(),
                        member.workdir().display().to_string(),
                    ]);
                    repos.push(format!(
                        "- {}, in the worktree {}",
                        member.repo().display(),
                        member.workdir().display()
                    ));
                }
                text.push_str(&format!(
                    "\n\nThis ticket spans these repositories of the group, each on the branch `{}` in a worktree of its own; work and commit only in the worktree of each one you change, never in the repository itself (the person works there). tmrw opens their pull requests:\n{}",
                    set.branch(),
                    repos.join("\n")
                ));
                folder.clone()
            }
            None => watched.root.clone(),
        };
        let reply = self.spawn(&cwd.display().to_string(), text, args)?;
        if let (Some((sets, mut set, _)), Reply::Started { session }) = (set, &reply) {
            set.worked_by(session);
            sets.put(&set);
        }
        // The tracker shows it taken; it moving elsewhere afterwards is a conflict in the inbox.
        // A backlog line has no such state: its box is checked by the delivering PR.
        if ticket.source.starts_with("github:") {
            self.work.write(
                &watched.root,
                &ticket.source,
                &ticket.reference,
                tmrw_work::TicketState::Working,
                Vec::new(),
            );
        }
        if let (Reply::Started { session }, Ok(journal)) = (
            &reply,
            tmrw_store::Journal::open(self.data.join("journal.db")),
        ) {
            let _ = journal.record_session_work(&tmrw_store::SessionWork {
                session_id: session.clone(),
                source: Some(ticket.source.clone()),
                reference: Some(ticket.reference.clone()),
                objective: ticket.objective.clone(),
            });
        }
        Ok(reply)
    }

    /// The projects and the sessions of the page, for the Journal page.
    fn journal_scope(&self) -> (Vec<String>, Vec<tmrw_web_types::Session>) {
        let vue = self.vue();
        (
            vue.projects.keys().cloned().collect(),
            vue.rows.values().cloned().collect(),
        )
    }

    /// The prompt, followed by the paths of the files the web attached, which the model reads.
    fn with_attachments(&self, text: String, ids: &[String]) -> String {
        let uploads = tmrw_web::Uploads::new(self.data.join("uploads"));
        let paths: Vec<String> = ids
            .iter()
            .filter_map(|id| uploads.path(id))
            .map(|path| format!("- {}", path.display()))
            .collect();
        if paths.is_empty() {
            return text;
        }
        format!("{text}\n\nAttached files:\n{}", paths.join("\n"))
    }

    /// The Code page of a project the daemon knows.
    fn code(&self, project: &str) -> Result<tmrw_web::Code, Rejected> {
        self.vue()
            .projects
            .contains_key(project)
            .then(|| tmrw_web::Code::new(PathBuf::from(project)))
            .ok_or_else(|| Rejected::new(format!("{project} is not a project of the daemon")))
    }

    /// The page of teammate `id` of a session of the daemon, read only, from the journal: a
    /// teammate is a subagent session of its lead, not a session of the daemon.
    /// A session the journal knows and no worker holds any more, stopped or ended: its page,
    /// read from the journal, in read mode.
    /// A session this machine started on a host.
    fn away(&self, id: &str) -> Option<SessionProjection> {
        super::routing::AwayFile::of(&self.data)
            .find(id)
            .map(|away| away_page(&away))
    }

    fn archived(&self, id: &str) -> Option<SessionProjection> {
        archived_page(&self.data.join("journal.db"), id)
    }

    fn teammate(&self, id: &str) -> Option<SessionProjection> {
        let (lead, task) = self.pages().iter().find_map(|(lead, page)| {
            let detail = page.projection.detail();
            let task = detail
                .tasks
                .into_iter()
                .find(|task| task.kind == "teammate" && task.id == id)?;
            Some((lead.clone(), task))
        })?;
        let card = self.card(&lead)?;
        let journal = tmrw_store::Journal::open(self.data.join("journal.db")).ok()?;
        let messages = journaled(&journal, id);
        let ended = task.ended_at.is_some() || journal.subagent_end(id).ok().flatten().is_some();
        let identity = SessionIdentity {
            id: SessionId(id.to_owned()),
            title: format!("{} · {}", task.name, card.name),
            project: card.cwd.display().to_string(),
            account: String::new(),
            model: String::new(),
            host: String::new(),
            worktree: String::new(),
            journal: String::new(),
            permission: PermissionMode::Ask,
            started_at: task.started_at,
            classifier: None,
            version: super::protocol::VERSION.to_owned(),
        };
        Some(SessionProjection::replay(identity, &messages, ended))
    }

    fn card(&self, id: &str) -> Option<Card> {
        self.jobs.list().into_iter().find(|card| card.id == id)
    }

    fn spawn(&self, project: &str, text: String, args: Vec<String>) -> Result<Reply, Rejected> {
        if !Path::new(project).is_dir() {
            return Err(Rejected::new(format!("{project} is not a folder")));
        }
        let queued = super::queue::Queued {
            id: crate::session::uuid(),
            project: project.to_owned(),
            text,
            args,
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs()),
        };
        if self.queue.has_room(self.running()) && self.share_has_room(Path::new(project)) {
            return self.launch(queued);
        }
        // Every place is taken: it starts as soon as one frees, in its turn.
        let id = queued.id.clone();
        self.queue.push(queued);
        self.sync();
        Ok(Reply::Started { session: id })
    }

    /// Starts a session of `project` on `host`, in the copy of the project there.
    async fn place(
        &self,
        host: &str,
        project: &str,
        text: String,
        args: Vec<String>,
    ) -> Result<Reply, Rejected> {
        let id = crate::session::uuid();
        let launch = Launch {
            id: id.clone(),
            name: None,
            cwd: PathBuf::from(project),
            exe: PathBuf::new(),
            args,
            prompt: Some(text).filter(|text| !text.trim().is_empty()),
            env: Vec::new(),
            resume_from: None,
        };
        let dirs =
            tmrw_config::Dirs::from_env().map_err(|error| Rejected::new(error.to_string()))?;
        let registry = crate::projects::RegistryFile::of_machine(&self.data);
        let hosts = super::routing::SshHosts::of(&dirs);
        super::routing::Dispatch::new(&registry, &hosts)
            .place(host, launch)
            .await
            .map_err(Rejected::new)?;
        Ok(Reply::Started { session: id })
    }

    fn launch(&self, queued: super::queue::Queued) -> Result<Reply, Rejected> {
        let super::queue::Queued {
            id,
            project,
            text,
            args,
            ..
        } = queued;
        let launch = Launch {
            id: id.clone(),
            name: None,
            cwd: PathBuf::from(project),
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

/// A ticket of the journal as the Tickets page shows it; `None` for a state it does not know.
fn web_ticket(watched: super::work::WatchedTicket) -> Option<tmrw_web_types::Ticket> {
    let observed = watched.row.ticket;
    let state = match tmrw_work::TicketState::parse(&observed.state)? {
        tmrw_work::TicketState::Waiting => SessionState::Waiting,
        tmrw_work::TicketState::Working => SessionState::Working,
        tmrw_work::TicketState::Paused => SessionState::Paused,
        tmrw_work::TicketState::Todo => SessionState::Queued,
        tmrw_work::TicketState::Delivered => SessionState::Done,
    };
    let source = match observed.source.strip_prefix("github:") {
        Some(_) => format!("issue {}", observed.reference),
        None => observed
            .source
            .strip_prefix("backlog:")
            .map(Path::new)
            .and_then(|file| file.strip_prefix(&watched.root).ok())
            .map_or_else(
                || observed.source.clone(),
                |file| file.display().to_string(),
            ),
    };
    Some(tmrw_web_types::Ticket {
        id: format!("{} {}", observed.source, observed.reference),
        title: observed.title,
        objective: observed
            .objective
            .map(|name| super::objectives::id(&watched.root.display().to_string(), &name)),
        project: watched.root.display().to_string(),
        state,
        session: watched.session,
        source,
        mine: false,
        assignee: observed.assignee,
        labels: observed.labels,
        repos: Vec::new(),
        group_repos: Vec::new(),
        prs: Vec::new(),
    })
}

/// Fills the repositories of a group ticket and the pull requests of its set.
fn with_set(
    mut ticket: tmrw_web_types::Ticket,
    data: &Path,
    sets: &super::pr_set::PrSets,
) -> tmrw_web_types::Ticket {
    use super::pr_set::PrState;
    use tmrw_web_types::{SetPr, SetPrState};
    let Some(group) = crate::projects::SessionGroup::of(data, Path::new(&ticket.project)) else {
        return ticket;
    };
    let shown = |path: &Path| path.display().to_string();
    ticket.group_repos = group.paths().iter().map(|path| shown(path)).collect();
    match sets.get(&ticket.id) {
        Some(set) => {
            ticket.repos = set.members().iter().map(|m| shown(m.repo())).collect();
            ticket.prs = set
                .members()
                .iter()
                .map(|member| {
                    let (state, reason) = match member.state() {
                        PrState::Branch => (SetPrState::Branch, None),
                        PrState::Pending => (SetPrState::Pending, None),
                        PrState::Ready => (SetPrState::Ready, None),
                        PrState::Failed(why) => (SetPrState::Failed, Some(why.clone())),
                        PrState::Merged => (SetPrState::Merged, None),
                    };
                    SetPr {
                        repo: shown(member.repo()),
                        number: member.number(),
                        url: member.url().map(str::to_owned),
                        state,
                        reason,
                    }
                })
                .collect();
        }
        None => {
            ticket.repos = super::pr_set::deduce(&ticket.title, &ticket.labels, group.paths())
                .iter()
                .map(|path| shown(path))
                .collect();
        }
    }
    ticket
}

fn refused(error: RpcError) -> Rejected {
    Rejected::new(error.message)
}

#[async_trait]
impl Backend for DaemonBackend {
    fn snapshot(&self) -> Snapshot {
        let registry = tmrw_config::Dirs::from_env()
            .ok()
            .map(|dirs| dirs.accounts_registry());
        let accounts = registry
            .as_deref()
            .map(super::accounts::listed)
            .unwrap_or_default();
        let auto_switch = registry.as_deref().is_some_and(super::accounts::switches);
        // Everything that reads the page itself comes first: the guard below is not reentrant.
        let periods = self.periods();
        let objectives = self.piloted(super::objectives::list(
            &self.web_tickets(),
            tmrw_store::Journal::open(self.data.join("journal.db"))
                .ok()
                .as_ref(),
            jiff::Timestamp::now().as_second(),
        ));
        let vue = self.vue();
        let modes = self.modes().load();
        Snapshot {
            seq: vue.seq,
            hosts: vec![Host {
                id: "local".to_owned(),
                name: super::system::hostname(),
                detail: "local".to_owned(),
                online: true,
                slots: u32::try_from(session_cap()).unwrap_or(u32::MAX),
                cpu_pct: 0,
            }],
            accounts,
            projects: vue
                .projects
                .values()
                .cloned()
                .map(|mut project| {
                    (project.ticket_source, project.repo) =
                        self.work.source(Path::new(&project.path));
                    project.mode = Some(if modes.on(&project.path) {
                        tmrw_web_types::Autopilot::Auto
                    } else {
                        tmrw_web_types::Autopilot::Manual
                    });
                    project
                })
                .collect(),
            decisions: vue.decisions.values().cloned().collect(),
            sessions: vue.rows.values().cloned().collect(),
            routines: vue.routines.values().cloned().collect(),
            periods,
            objectives,
            settings: Settings {
                auto_switch,
                autopilot: modes.global,
                quiet_hours: quiet_hours(),
            },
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
        let Some(card) = self.card(id) else {
            return self
                .teammate(id)
                .or_else(|| self.archived(id))
                .or_else(|| self.away(id))
                .map(|page| page.detail());
        };
        let standing = tmrw_config::Dirs::from_env().ok().and_then(|dirs| {
            super::quota::standing(
                &dirs.accounts_registry(),
                &dirs.data().join(super::quota::FILE),
                super::quota::account_flag(&card.args).as_deref(),
                Some(&card.id),
                super::quota::now(),
            )
        });
        let mut pages = self.pages();
        let page = pages
            .entry(card.id.clone())
            .or_insert_with(|| Page::new(&card, &self.data.join("journal.db")));
        page.projection.stand(standing);
        Some(page.projection.detail())
    }

    fn follow_session(&self, id: &str, since: Option<u64>) -> Option<Follow<DetailDelta>> {
        let Some(card) = self.card(id) else {
            // A teammate's page, or a session no worker holds any more, is read once: nothing
            // live follows it.
            let page = Page::new_from(
                self.teammate(id)
                    .or_else(|| self.archived(id))
                    .or_else(|| self.away(id))?,
            );
            return Some(page.follow(since));
        };
        Some(
            self.pages()
                .entry(card.id.clone())
                .or_insert_with(|| Page::new(&card, &self.data.join("journal.db")))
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
                let args = start_args(&session);
                let host = session.host.clone();
                let text = self.with_attachments(session.text, &session.attachments);
                match host.filter(|host| host != crate::projects::LOCAL) {
                    Some(host) => self
                        .place(&host, &session.project, text, args)
                        .await
                        .map(Some),
                    None => self.spawn(&session.project, text, args).map(Some),
                }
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
                command: command @ tmrw_core::Command::Prompt { .. },
            } => {
                // A session the daemon runs gets the text in its terminal; a terminal session of
                // the person (no worker) over its control channel, as a command.
                let typed = match &command {
                    tmrw_core::Command::Prompt { text, .. } => {
                        self.jobs.reply(&session, text).await.is_ok()
                    }
                    _ => false,
                };
                if typed || self.jobs.command(&session, &command) {
                    Ok(None)
                } else {
                    Err(Rejected::new("the session is not connected"))
                }
            }
            Command::ResolveDecision {
                id, choice, note, ..
            } => match id.strip_prefix(&format!("{INBOX}/")) {
                Some(entry) => self.settle(entry, choice, note).await.map(|()| None),
                None => self.resolve(&id, choice, note).map(|()| None),
            },
            Command::SetModel { id, model } => {
                self.jobs
                    .relaunch_with(&id, exe(), "model", &model)
                    .await
                    .map_err(refused)?;
                Ok(None)
            }
            Command::SetPermission { id, mode } => {
                let mode = match mode {
                    tmrw_web_types::PermissionMode::Ask => "default",
                    tmrw_web_types::PermissionMode::Auto => "auto",
                    tmrw_web_types::PermissionMode::Plan => "plan",
                };
                self.jobs
                    .relaunch_with(&id, exe(), "permission-mode", mode)
                    .await
                    .map_err(refused)?;
                Ok(None)
            }
            Command::SetSessionAccount { id, account } => {
                let name = account
                    .rsplit_once('/')
                    .map_or(account.as_str(), |(_, name)| name);
                self.jobs
                    .relaunch_with(&id, exe(), "account", name)
                    .await
                    .map_err(refused)?;
                Ok(None)
            }
            Command::SnoozeDecision { id } => {
                let deltas = self
                    .vue()
                    .snooze(&id)
                    .ok_or_else(|| Rejected::new("no such decision"))?;
                for delta in deltas {
                    let _ = self.live.send(delta);
                }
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
            Command::SetSetting { scope, key, value } => {
                let page = self
                    .settings_page()
                    .ok_or_else(|| Rejected::new("there is no folder of tmrw for the settings"))?;
                page.set(&scope, &key, &value).map_err(Rejected::new)?;
                Ok(None)
            }
            Command::ResetSetting { scope, key } => {
                let page = self
                    .settings_page()
                    .ok_or_else(|| Rejected::new("there is no folder of tmrw for the settings"))?;
                page.reset(&scope, &key).map_err(Rejected::new)?;
                Ok(None)
            }
            Command::SetSandboxMode { mode } => {
                super::system::change_sandbox(super::system::SandboxChange::Mode(mode))
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::SetSandboxStrict { strict } => {
                super::system::change_sandbox(super::system::SandboxChange::Strict(strict))
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::ExcludeSandboxCommand { pattern } => {
                super::system::change_sandbox(super::system::SandboxChange::Exclude(pattern))
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::RunMaintenance { id } => {
                super::system::run_maintenance(&self.data, &id).map_err(Rejected::new)?;
                Ok(None)
            }
            Command::AnswerServiceOffer { install } => {
                let dirs = tmrw_config::Dirs::from_env()
                    .map_err(|error| Rejected::new(error.to_string()))?;
                super::ServiceOffer::new(&dirs)
                    .answer(install)
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::CleanWorktrees { .. } => {
                let projects: Vec<PathBuf> =
                    self.jobs.list().into_iter().map(|card| card.cwd).collect();
                super::system::clean(&projects).await;
                Ok(None)
            }
            Command::RevokeDevice { name } => {
                Devices::new(&self.data)
                    .revoke_named(&name)
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::SaveFile {
                project,
                path,
                text,
            } => {
                let code = self.code(&project)?;
                tokio::task::spawn_blocking(move || code.save(&path, &text))
                    .await
                    .map_err(|error| Rejected::new(error.to_string()))?
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::SetExtension {
                name,
                project,
                enabled,
            } => {
                let page = self.extensions_page()?;
                let project = project.filter(|id| self.vue().projects.contains_key(id));
                tokio::task::spawn_blocking(move || page.set(&name, project.as_deref(), enabled))
                    .await
                    .map_err(|error| Rejected::new(error.to_string()))?
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::SetAutopilot { objective, mode } => {
                let project = objective.split_once('#').map_or("", |(project, _)| project);
                if !self.piloted_roots().iter().any(|root| root == project) {
                    return Err(Rejected::new(format!(
                        "{project} is not a project of the daemon: add it to pilot its backlog"
                    )));
                }
                self.modes().set(&objective, mode).map_err(Rejected::new)?;
                Ok(None)
            }
            Command::SetAutopilotGlobal { enabled } => {
                self.modes().set_global(enabled).map_err(Rejected::new)?;
                Ok(None)
            }
            Command::SetProjectPilot { project, enabled } => {
                self.piloted_project(&project)?;
                self.modes()
                    .set_project(&project, enabled)
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::PilotNext { project } => {
                self.piloted_project(&project)?;
                self.modes().set_go(&project, true).map_err(Rejected::new)?;
                Ok(None)
            }
            Command::JoinHost { code } => {
                let dirs = tmrw_config::Dirs::from_env()
                    .map_err(|_| Rejected::new("there is no folder of tmrw for the hosts"))?;
                let host = crate::remote::join(&dirs, &code)
                    .await
                    .map_err(Rejected::new)?;
                Ok(Some(Reply::Answer {
                    text: host,
                    actions: Vec::new(),
                }))
            }
            Command::AddHost {
                host,
                accounts,
                dev,
            } => {
                let dirs = tmrw_config::Dirs::from_env()
                    .map_err(|_| Rejected::new("there is no folder of tmrw for the hosts"))?;
                let channel = crate::update::channel_name(&dirs);
                let mut log = Vec::new();
                let text = crate::remote::add(&dirs, &host, &channel, dev, &accounts, &mut log)
                    .await
                    .map_err(Rejected::new)?;
                Ok(Some(Reply::Answer {
                    text,
                    actions: Vec::new(),
                }))
            }
            Command::ForgetHost { host } => {
                let dirs = tmrw_config::Dirs::from_env()
                    .map_err(|_| Rejected::new("there is no folder of tmrw for the hosts"))?;
                match crate::remote::forget(&dirs.config().join("remotes.json"), &host) {
                    Ok(true) => Ok(None),
                    Ok(false) => Err(Rejected::new(format!("no remote named {host}"))),
                    Err(error) => Err(Rejected::new(error.to_string())),
                }
            }
            Command::SetAutoSwitch { enabled } => {
                let dirs = tmrw_config::Dirs::from_env()
                    .map_err(|_| Rejected::new("there is no folder of tmrw for the accounts"))?;
                super::accounts::set_auto_switch(&dirs.accounts_registry(), enabled)
                    .await
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::AnswerTrust { folder, trust } => {
                if trust {
                    let dirs = tmrw_config::Dirs::from_env()
                        .map_err(|_| Rejected::new("there is no folder of tmrw for the trust"))?;
                    let folder = PathBuf::from(folder);
                    let home = std::env::var_os("HOME").map(PathBuf::from);
                    let root = tmrw_config::project_root(&folder, home.as_deref());
                    let inventory = crate::trust::Inventory::read(&root, &folder);
                    crate::trust::TrustStore::in_dir(dirs.config())
                        .trust(&folder, &inventory)
                        .map_err(Rejected::new)?;
                }
                Ok(None)
            }
            Command::SwitchAccount { to, .. } => {
                let dirs = tmrw_config::Dirs::from_env()
                    .map_err(|_| Rejected::new("there is no folder of tmrw for the accounts"))?;
                super::accounts::switch(&dirs.accounts_registry(), &to)
                    .await
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::ConnectSource { project, source } => {
                let root = PathBuf::from(&project);
                if !self.vue().projects.contains_key(&project) {
                    return Err(Rejected::new(format!("{project} is not a project")));
                }
                let github = match source {
                    TicketSource::None => None,
                    TicketSource::BacklogFile => {
                        let file = root.join(tmrw_work::BacklogFile::DEFAULT);
                        if super::backlog_of(&root).is_none() {
                            if let Some(dir) = file.parent() {
                                std::fs::create_dir_all(dir)
                                    .map_err(|e| Rejected::new(e.to_string()))?;
                            }
                            std::fs::write(&file, "# Backlog\n")
                                .map_err(|e| Rejected::new(e.to_string()))?;
                        }
                        Some(None)
                    }
                    TicketSource::GithubIssues => {
                        let repo = super::projects::github_remote(&root).ok_or_else(|| {
                            Rejected::new(format!("{project} has no GitHub remote"))
                        })?;
                        Some(Some(repo))
                    }
                    TicketSource::GithubProjects | TicketSource::Linear => {
                        return Err(Rejected::new(
                            "the daemon reads tickets from a backlog file or GitHub issues only",
                        ));
                    }
                };
                self.work.connect(root, github).map_err(Rejected::new)?;
                Ok(None)
            }
            Command::SyncTickets { project } => {
                for root in self.vue().projects.keys() {
                    let _ = self.work.watch(PathBuf::from(root), None);
                }
                self.work.sync(project.as_deref().map(Path::new));
                Ok(None)
            }
            Command::ApplyLever { objective, lever } => {
                let detail = self
                    .objective(&objective)
                    .flatten()
                    .ok_or_else(|| Rejected::new(format!("no objective {objective}")))?;
                let piloted = self.piloted_roots().contains(&detail.objective.project);
                let (_, remedy) = super::objectives::levers(&detail.objective, piloted)
                    .into_iter()
                    .nth(lever as usize)
                    .ok_or_else(|| Rejected::new("this lever is no longer offered"))?;
                match remedy {
                    super::objectives::Remedy::Autopilot => self
                        .modes()
                        .set(&objective, tmrw_web_types::Autopilot::Auto),
                    super::objectives::Remedy::Target(at) => {
                        self.modes().set_target(&objective, at)
                    }
                }
                .map_err(Rejected::new)?;
                self.sync();
                Ok(None)
            }
            Command::MoveUp { id } => {
                if !self.queue.move_up(&id) {
                    return Err(Rejected::new(format!("{id} is not in the queue")));
                }
                self.sync();
                Ok(None)
            }
            // A queued session starts beyond the ceiling, once; a ticket to do goes to an agent.
            Command::StartNow { id } => match self.queue.take(&id) {
                Some(queued) => {
                    let reply = self.launch(queued);
                    self.sync();
                    reply.map(Some)
                }
                None => self.give_to_agent(&id).await.map(Some),
            },
            Command::GiveToAgent { ticket } => self.give_to_agent(&ticket).await.map(Some),
            Command::SetTicketRepos { ticket, repos } => {
                self.set_ticket_repos(&ticket, repos).map(|()| None)
            }
            Command::RetryPr { number } => {
                let pr = self.open_pr(number).await?;
                super::prs::retry(Path::new(&pr.project), &pr.branch)
                    .await
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::MergePr { number } => {
                let pr = self.open_pr(number).await?;
                super::prs::merge(Path::new(&pr.project), number)
                    .await
                    .map_err(Rejected::new)?;
                Ok(None)
            }
            Command::AddProject { project, .. } => {
                let list = super::projects::ProjectList::new(&self.data);
                super::projects::add(&list, project)
                    .await
                    .map_err(Rejected::new)?;
                self.sync();
                Ok(None)
            }
            Command::AnswerProposal { key, accept } => {
                self.registry_change(|registry, folders| registry.answer(&key, accept, folders))
            }
            Command::RenameGroup { group, name } => {
                self.registry_change(|registry, _| registry.rename_group(&group, &name))
            }
            Command::MergeGroups { into, from } => {
                self.registry_change(|registry, _| registry.merge_groups(&into, &from))
            }
            Command::DetachProject { group, project } => {
                self.registry_change(|registry, _| registry.detach(&group, &project))
            }
            Command::ArchiveProject { project, archived } => {
                self.registry_change(|registry, _| registry.archive(&project, archived))
            }
            Command::SetGroup {
                group,
                color,
                budget_cents,
                slots,
            } => self.registry_change(|registry, _| {
                let settings = crate::projects::GroupSettings {
                    color,
                    budget_cents,
                    slots,
                };
                registry.set_settings(&group, settings)
            }),
            Command::Commit { project, message } => {
                let code = self.code(&project)?;
                tokio::task::spawn_blocking(move || code.commit(&message))
                    .await
                    .map_err(|error| Rejected::new(error.to_string()))?
                    .map_err(Rejected::new)?;
                Ok(None)
            }
        }
    }

    fn extensions(&self, project: Option<&str>) -> Option<tmrw_web_types::Extensions> {
        let project = project.filter(|id| self.vue().projects.contains_key(*id));
        let mut page = self.extensions_page().ok()?.list(project);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| {
                i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
            });
        let week_ago = now.saturating_sub(7 * 24 * 3600 * 1000);
        let plugins = tmrw_store::Journal::open(self.data.join("journal.db"))
            .and_then(|journal| journal.plugin_tokens_since(week_ago))
            .unwrap_or_default();
        page.items.extend(
            plugins
                .into_iter()
                .map(|(name, tokens)| tmrw_web_types::Extension {
                    kind: tmrw_web_types::ExtensionKind::Plugin,
                    scope: format!("plugin:{name}"),
                    name,
                    model: None,
                    description: String::new(),
                    uses_7d: None,
                    tokens_7d: Some(tokens),
                    enabled: true,
                }),
        );
        Some(page)
    }

    fn history(
        &self,
        q: &str,
        state: Option<SessionState>,
        repo: Option<&str>,
    ) -> Option<tmrw_web_types::History> {
        let journal = tmrw_store::Journal::open(self.data.join("journal.db")).ok()?;
        let (projects, rows) = self.journal_scope();
        let filter = super::journal_page::Filter {
            q: q.to_owned(),
            state,
            repo: repo.map(str::to_owned),
        };
        Some(super::journal_page::JournalPage::new(&journal, &projects, &rows).history(&filter))
    }

    fn capacity(&self) -> Option<tmrw_web_types::CapacityReport> {
        let journal = tmrw_store::Journal::open(self.data.join("journal.db")).ok()?;
        let (projects, _) = self.journal_scope();
        let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
        let to = now.timestamp().as_second();
        let midnight = now
            .start_of_day()
            .map_or(to - to % DAY, |day| day.timestamp().as_second());
        Some(super::capacity::report(&journal, &projects, to, midnight))
    }

    fn bilan(&self, period: tmrw_web_types::BilanPeriod) -> Option<tmrw_web_types::Bilan> {
        let journal = tmrw_store::Journal::open(self.data.join("journal.db")).ok()?;
        let (projects, rows) = self.journal_scope();
        let now = jiff::Timestamp::now().as_second();
        Some(super::journal_page::JournalPage::new(&journal, &projects, &rows).bilan(period, now))
    }

    async fn discover(
        &self,
        _host: &str,
        group: Option<&str>,
    ) -> Option<tmrw_web_types::Discovery> {
        let known: Vec<String> = self.vue().projects.keys().cloned().collect();
        let list = super::projects::ProjectList::new(&self.data);
        let repos = match group {
            Some(group) => super::projects::org_repos(&list, group).await,
            None => super::projects::repos().await,
        };
        Some(super::projects::discover(
            list.registry().folders().workspace(),
            &known,
            repos,
        ))
    }

    fn registry(&self) -> Option<tmrw_web_types::ProjectRegistry> {
        let list = super::projects::ProjectList::new(&self.data);
        list.registry()
            .load()
            .ok()
            .map(|registry| super::projects::view(&registry))
    }

    async fn pull_requests(&self) -> Option<tmrw_web_types::PullRequests> {
        let roots: Vec<PathBuf> = self.vue().projects.keys().map(PathBuf::from).collect();
        let lists =
            futures::future::join_all(roots.iter().map(|root| super::prs::list(root))).await;
        let mut items: Vec<tmrw_web_types::PullRequest> = lists.into_iter().flatten().collect();
        if let Ok(journal) = tmrw_store::Journal::open(self.data.join("journal.db")) {
            for pr in &mut items {
                pr.session = journal
                    .session_for_pr(&pr.number.to_string())
                    .ok()
                    .flatten();
            }
        }
        items.sort_by_key(|pr| std::cmp::Reverse(pr.created_at));
        Some(tmrw_web_types::PullRequests {
            items,
            auto_merge: Vec::new(),
        })
    }

    async fn attachment(&self, id: &str) -> Option<Option<(String, Vec<u8>)>> {
        self.inbox.as_ref()?;
        let journal = self.data.join("journal.db");
        let id = id.to_owned();
        let found = tokio::task::spawn_blocking(move || {
            let entry = tmrw_store::Journal::open(journal)
                .ok()?
                .inbox_entry(&id)
                .ok()??;
            let file = PathBuf::from(entry.question["file"].as_str()?);
            let size = std::fs::metadata(&file).ok()?.len();
            if entry.kind != tmrw_core::InboxKind::Notice || size > ATTACHMENT_MAX {
                return None;
            }
            let name = file.file_name()?.to_string_lossy().into_owned();
            Some((name, std::fs::read(&file).ok()?))
        })
        .await
        .ok()
        .flatten();
        Some(found)
    }

    async fn delivery(&self, number: u32) -> Option<Option<tmrw_web_types::Delivery>> {
        let roots: Vec<PathBuf> = self.vue().projects.keys().map(PathBuf::from).collect();
        let mut found = None;
        for root in &roots {
            if let Some(delivery) = super::prs::delivery(root, number).await {
                found = Some(delivery);
                break;
            }
        }
        let Some(mut delivery) = found else {
            return Some(None);
        };
        if let Ok(journal) = tmrw_store::Journal::open(self.data.join("journal.db"))
            && let Ok(Some(session)) = journal.session_for_pr(&number.to_string())
        {
            let ids = [session.clone()];
            if let Ok(cost) = journal.sessions_cost(&ids) {
                delivery.equiv_cents = cost.cost_micro_usd / 10_000;
                delivery.cache_pct = cost
                    .cache_hit_rate()
                    .map_or(0, |rate| (rate * 100.0).round() as u32);
            }
            delivery.account = journal
                .session_account(&session)
                .ok()
                .flatten()
                .unwrap_or_default();
            if let Ok(times) = journal.prompt_times(&session)
                && let (Some(first), Some(last)) = (times.first(), times.last())
            {
                delivery.secs = u32::try_from((last - first).max(0) / 1000).unwrap_or(u32::MAX);
            }
        }
        Some(Some(delivery))
    }

    fn tickets(&self) -> Option<Vec<tmrw_web_types::Ticket>> {
        Some(self.web_tickets())
    }

    fn objective(&self, id: &str) -> Option<Option<tmrw_web_types::ObjectiveDetail>> {
        let journal = tmrw_store::Journal::open(self.data.join("journal.db")).ok();
        let now = jiff::Timestamp::now().as_second();
        Some(
            super::objectives::detail(id, self.web_tickets(), journal.as_ref(), now).map(
                |mut detail| {
                    detail.objective = self.piloted(vec![detail.objective]).remove(0);
                    let piloted = self.piloted_roots().contains(&detail.objective.project);
                    detail.levers = super::objectives::levers(&detail.objective, piloted)
                        .into_iter()
                        .map(|(lever, _)| lever)
                        .collect();
                    detail
                },
            ),
        )
    }

    fn uploads(&self) -> Option<tmrw_web::Uploads> {
        Some(tmrw_web::Uploads::new(self.data.join("uploads")))
    }

    fn code_root(&self, project: Option<&str>) -> Option<(String, PathBuf)> {
        let vue = self.vue();
        let id = project
            .filter(|id| vue.projects.contains_key(*id))
            .map(str::to_owned)
            .or_else(|| vue.projects.keys().next().cloned())?;
        Some((id.clone(), PathBuf::from(id)))
    }

    fn settings(&self, scope: &str) -> Option<Result<tmrw_web_types::SettingsDoc, Rejected>> {
        Some(self.settings_page()?.doc(scope).map_err(Rejected::new))
    }

    async fn route(&self, project: &str) -> Option<tmrw_web_types::HostRoute> {
        let dirs = tmrw_config::Dirs::from_env().ok()?;
        let registry = crate::projects::RegistryFile::of_machine(&self.data);
        let hosts = super::routing::SshHosts::of(&dirs);
        let free = session_cap().saturating_sub(self.running());
        let routed = super::routing::Dispatch::new(&registry, &hosts)
            .route(Path::new(project), None, free)
            .await
            .ok()?;
        Some(routed.view())
    }

    async fn system(&self) -> Option<tmrw_web_types::SystemReport> {
        let cards = self.jobs.list();
        let projects: Vec<PathBuf> = cards.iter().map(|card| card.cwd.clone()).collect();
        let titles = |id: &str| {
            cards
                .iter()
                .find(|card| card.id == id)
                .map(|card| card.name.clone())
                .unwrap_or_else(|| id.chars().take(8).collect())
        };
        let remotes = tmrw_config::Dirs::from_env()
            .map(|dirs| crate::remote::hosts(&dirs.config().join("remotes.json")))
            .unwrap_or_default();
        Some(super::system::report(&self.data, &projects, remotes, &titles).await)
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
    /// The folders the sessions work in.
    projects: BTreeMap<String, Project>,
    /// The requests the sessions wait on, by `session/request`.
    decisions: BTreeMap<String, Decision>,
    /// The decisions put aside (`SnoozeDecision`), until when.
    snoozed: BTreeMap<String, (std::time::Instant, Decision)>,
    kept: VecDeque<Delta>,
}

impl Vue {
    /// Puts the rows in line with the cards; the deltas it took.
    /// `added` are the projects added by hand, which have no session yet.
    fn refresh(
        &mut self,
        cards: &[Card],
        queued: &[super::queue::Queued],
        away: &[Session],
        routines: Vec<Routine>,
        added: &[String],
    ) -> Vec<Delta> {
        let rows: BTreeMap<String, Session> = cards
            .iter()
            .map(|card| (card.id.clone(), row(card)))
            .chain(
                queued
                    .iter()
                    .map(|queued| (queued.id.clone(), queued_row(queued))),
            )
            .chain(away.iter().map(|row| (row.id.clone(), row.clone())))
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
        let mut projects = BTreeMap::new();
        let paths = cards
            .iter()
            .map(|card| card.cwd.display().to_string())
            .chain(added.iter().cloned());
        for path in paths {
            if projects.contains_key(&path) {
                continue;
            }
            let project = self
                .projects
                .get(&path)
                .cloned()
                .unwrap_or_else(|| project(&path));
            projects.insert(path, project);
        }
        changes.extend(
            projects
                .iter()
                .filter(|(id, project)| self.projects.get(*id) != Some(project))
                .map(|(_, project)| Change::ProjectUpsert {
                    value: project.clone(),
                }),
        );
        self.projects = projects;
        let gone: Vec<String> = self
            .decisions
            .keys()
            .filter(|id| {
                id.split_once('/')
                    .is_none_or(|(session, _)| !self.rows.contains_key(session))
            })
            .cloned()
            .collect();
        for id in gone {
            self.decisions.remove(&id);
            changes.push(Change::DecisionRemove { id });
        }
        changes.extend(self.wake());
        self.number(changes)
    }

    /// Puts the decisions of `session` in line with `list`; the deltas it took.
    fn decide(&mut self, session: &str, list: Vec<Decision>) -> Vec<Delta> {
        let prefix = format!("{session}/");
        let mut changes: Vec<Change> = self
            .decisions
            .keys()
            .filter(|id| id.starts_with(&prefix) && !list.iter().any(|d| &d.id == *id))
            .map(|id| Change::DecisionRemove { id: id.clone() })
            .collect();
        for change in &changes {
            if let Change::DecisionRemove { id } = change {
                self.decisions.remove(id);
            }
        }
        for decision in list {
            if self.snoozed.contains_key(&decision.id) {
                continue;
            }
            if !self.decisions.contains_key(&decision.id) {
                self.decisions.insert(decision.id.clone(), decision.clone());
                changes.push(Change::DecisionUpsert { value: decision });
            }
        }
        self.number(changes)
    }

    /// Takes the decision `id` out of the Vue once it is answered; the deltas it took.
    fn decide_one_less(&mut self, id: &str) -> Vec<Delta> {
        match self.decisions.remove(id) {
            Some(_) => self.number(vec![Change::DecisionRemove { id: id.to_owned() }]),
            None => Vec::new(),
        }
    }

    /// Puts the decision `id` aside for [`SNOOZE`]; the deltas it took.
    fn snooze(&mut self, id: &str) -> Option<Vec<Delta>> {
        let decision = self.decisions.remove(id)?;
        let until = std::time::Instant::now() + SNOOZE;
        self.snoozed.insert(id.to_owned(), (until, decision));
        Some(self.number(vec![Change::DecisionRemove { id: id.to_owned() }]))
    }

    /// Brings back the decisions whose snooze ran out and whose session still waits.
    fn wake(&mut self) -> Vec<Change> {
        let now = std::time::Instant::now();
        let due: Vec<String> = self
            .snoozed
            .iter()
            .filter(|(_, (until, _))| *until <= now)
            .map(|(id, _)| id.clone())
            .collect();
        let mut changes = Vec::new();
        for id in due {
            let Some((_, decision)) = self.snoozed.remove(&id) else {
                continue;
            };
            let waits = id
                .split_once('/')
                .is_some_and(|(session, _)| self.rows.contains_key(session));
            if waits {
                self.decisions.insert(id, decision.clone());
                changes.push(Change::DecisionUpsert { value: decision });
            }
        }
        changes
    }

    fn number(&mut self, changes: Vec<Change>) -> Vec<Delta> {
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
        JobState::Starting => (SessionState::Working, "starting".to_owned()),
        JobState::Working => (SessionState::Working, String::new()),
        JobState::Waiting => (
            SessionState::Waiting,
            card.waiting_for.clone().unwrap_or_default(),
        ),
        JobState::Idle => (SessionState::Waiting, "waiting for a message".to_owned()),
        JobState::Unresponsive => (SessionState::Failed, "not responding".to_owned()),
        JobState::Exited if card.crashes > 0 => (SessionState::Failed, "stopped".to_owned()),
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
        host: None,
        progress: None,
    }
}

/// A session this machine started on a host, as the Vue and Sessions show it: the card its host
/// gave at the last look, in the project here, with its host.
fn away_row(away: &super::routing::Away) -> Session {
    let card = away.card.clone().unwrap_or_else(|| Card {
        id: away.id.clone(),
        name: String::new(),
        cwd: PathBuf::new(),
        pid: None,
        kind: super::jobs::Kind::Background,
        state: JobState::Starting,
        waiting_for: None,
        crashes: 0,
        started: 0,
        updated: 0,
        args: Vec::new(),
    });
    Session {
        project: away.project.clone(),
        branch: away.branch.clone(),
        host: Some(away.host.clone()),
        ..row(&card)
    }
}

/// The page of a session this machine started on a host: what the last look saw of it, with the
/// diff its host gave by `session.diff`.
fn away_page(away: &super::routing::Away) -> SessionProjection {
    let row = away_row(away);
    let identity = SessionIdentity {
        id: SessionId(away.id.clone()),
        title: row.title,
        project: away.project.clone(),
        account: String::new(),
        model: String::new(),
        host: away.host.clone(),
        version: String::new(),
        worktree: away.copy.clone(),
        journal: String::new(),
        permission: PermissionMode::Ask,
        started_at: row.started_at,
        classifier: None,
    };
    let ended = matches!(row.state, SessionState::Done | SessionState::Failed);
    let mut page = SessionProjection::replay(identity, &[], ended);
    let patch = match &away.diff_error {
        Some(message) => Err(tmrw_core::SnapshotError::Failed {
            message: message.clone(),
        }),
        None => Ok(away.diff.clone()),
    };
    let diff = tmrw_core::Event::Diff {
        session_id: SessionId(away.id.clone()),
        scope: tmrw_core::DiffScope::Session,
        patch,
    };
    page.apply(&diff, jiff::Timestamp::now().as_second().max(0) as u64);
    page
}

/// A session waiting for a place, as the Sessions page shows it.
fn queued_row(queued: &super::queue::Queued) -> Session {
    let title: String = queued
        .text
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(60)
        .collect();
    Session {
        id: queued.id.clone(),
        title,
        project: queued.project.clone(),
        branch: String::new(),
        state: SessionState::Queued,
        status: "starts as soon as a slot frees up".to_owned(),
        account: String::new(),
        started_at: queued.at as i64,
        ended_at: None,
        objective: None,
        ticket: None,
        segments: Vec::new(),
        host: None,
        progress: None,
    }
}

/// The places of agents: `maxConcurrent` of the user's settings, else eight.
pub(super) fn session_cap() -> usize {
    let Ok(dirs) = tmrw_config::Dirs::from_env() else {
        return super::queue::DEFAULT_CAP;
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    tmrw_config::Config::load(&cwd, dirs.config())
        .max_concurrent()
        .ok()
        .flatten()
        .unwrap_or(super::queue::DEFAULT_CAP)
}

/// The places a session in `project` shares, the nearest wins: `maxConcurrent` set by the
/// project itself, else the places of its group; `None` leaves it to the ceiling of the daemon.
pub(super) fn share_of(data: &Path, project: &Path) -> Option<super::queue::Share> {
    let own = tmrw_config::Dirs::from_env().ok().and_then(|dirs| {
        let effective = tmrw_config::SettingsStore::open(
            tmrw_config::Schema::builtin(),
            project,
            dirs.config(),
        )
        .get("maxConcurrent", None)
        .ok()?;
        matches!(effective.decided_by(), Some(tmrw_config::Scope::Project))
            .then(|| effective.value()?.as_u64())
            .flatten()
    });
    if let Some(places) = own {
        let places = usize::try_from(places).unwrap_or(usize::MAX);
        return Some(super::queue::Share::new(
            places,
            vec![project.to_path_buf()],
        ));
    }
    let group = crate::projects::SessionGroup::of(data, project)?;
    // The places set on the group, else the `maxConcurrent` of its folder's `tmrw.jsonc`.
    let places = match group.group().settings().slots {
        Some(slots) => usize::try_from(slots).unwrap_or(usize::MAX),
        None => {
            let dirs = tmrw_config::Dirs::from_env().ok()?;
            let folder = group.folder()?;
            let effective = tmrw_config::SettingsStore::open(
                tmrw_config::Schema::builtin(),
                folder,
                dirs.config(),
            )
            .get("maxConcurrent", None)
            .ok()?;
            matches!(effective.decided_by(), Some(tmrw_config::Scope::Project))
                .then(|| effective.value()?.as_u64())
                .flatten()
                .and_then(|places| usize::try_from(places).ok())?
        }
    };
    let folders = group
        .paths()
        .iter()
        .cloned()
        .chain(group.folder().map(Path::to_path_buf))
        .collect();
    Some(super::queue::Share::new(places, folders))
}

/// The `autonomy` setting a session started in `root` takes, as the web shows it.
pub(super) fn autonomy(root: &Path) -> Autonomy {
    let Ok(dirs) = tmrw_config::Dirs::from_env() else {
        return Autonomy::Cautious;
    };
    let config = tmrw_config::Config::load(root, dirs.config());
    let config = match crate::projects::SessionGroup::of(dirs.data(), root) {
        Some(group) => match group.folder() {
            Some(folder) => config.in_group(folder),
            None => config,
        },
        None => config,
    };
    autonomy_of(&config)
}

fn autonomy_of(config: &tmrw_config::Config) -> Autonomy {
    match config.autonomy() {
        Ok("balanced") => Autonomy::Balanced,
        Ok("autonomous") => Autonomy::Autonomous,
        _ => Autonomy::Cautious,
    }
}

/// The arguments of a session started from the composer: its model, effort, agent, budget, and
/// the permission mode of the autonomy level it chose, which wins over the `autonomy` setting.
fn start_args(session: &tmrw_web_types::NewSession) -> Vec<String> {
    let mode = match session.autonomy {
        Autonomy::Cautious => "default",
        Autonomy::Balanced => "acceptEdits",
        Autonomy::Autonomous => "bypassPermissions",
    };
    let mut args = vec![format!("--permission-mode={mode}")];
    if let Some(model) = &session.model {
        args.push(format!("--model={model}"));
    }
    if let Some(effort) = &session.effort {
        args.push(format!("--effort={effort}"));
    }
    if let Some(agent) = &session.agent {
        args.push(format!("--agent={agent}"));
    }
    if let Some(cents) = session.budget_cents.filter(|cents| *cents > 0) {
        args.push(format!("--max-budget-usd={:.2}", cents as f64 / 100.0));
    }
    args
}

/// A folder the sessions work in, seen from the daemon: its branch, its backlog file.
fn project(path: &str) -> Project {
    let root = Path::new(path);
    let branch = std::fs::read_to_string(root.join(".git/HEAD"))
        .ok()
        .and_then(|head| {
            head.trim()
                .strip_prefix("ref: refs/heads/")
                .map(str::to_owned)
        })
        .unwrap_or_default();
    Project {
        id: path.to_owned(),
        host: "local".to_owned(),
        path: path.to_owned(),
        github: super::projects::github_remote(root).is_some(),
        // From the path, so a project keeps its color from one start to the next.
        color: 1 + (path.bytes().map(u32::from).sum::<u32>() % 3) as u8,
        branch,
        mode: None,
        autonomy: autonomy(root),
        ticket_source: TicketSource::None,
        repo: None,
        synced_at: None,
        backlog_file: root
            .join("docs/backlog.md")
            .is_file()
            .then(|| "docs/backlog.md".to_owned()),
        slots: 0,
        tickets: 0,
        pull_requests: 0,
        extensions: 0,
        ahead: 0,
    }
}

/// The answer that leaves a stuck session as it is.
const LEAVE: &str = "Leave";
/// The answer that takes the third rung.
const HAND_OFF: &str = "Hand off";

/// The largest file a notice offers for download from the page.
const ATTACHMENT_MAX: u64 = 100 * 1024 * 1024;

/// The prefix of the decisions of the inbox in the Vue.
const INBOX: &str = "inbox";
/// The entries of the inbox the Vue shows, and how often it reads them again.
const INBOX_SHOWN: usize = 50;
const INBOX_EVERY: std::time::Duration = std::time::Duration::from_secs(5);

/// An entry the inbox holds, as a decision of the Vue: what channels show of it (title, context,
/// options), its choices offered as answers, the recommended one first.
fn inbox_decision(entry: &tmrw_core::InboxEntry) -> Option<Decision> {
    use tmrw_core::InboxKind;
    let question = &entry.question;
    let first = &question["questions"][0];
    let pick = |key: &str| {
        [&question[key], &first[key]]
            .into_iter()
            .find(|value| !value.is_null())
            .cloned()
    };
    let text = |value: Option<serde_json::Value>| {
        value.and_then(|value| value.as_str().map(str::to_owned))
    };
    let label = |option: &serde_json::Value| {
        option
            .as_str()
            .or_else(|| option["choice"].as_str())
            .or_else(|| option["label"].as_str())
            .map(str::to_owned)
    };
    let (kind, signal) = match entry.kind {
        InboxKind::Budget => (DecisionKind::Budget, Signal::Warn),
        InboxKind::Notice => (DecisionKind::Question, Signal::Good),
        InboxKind::Escalation | InboxKind::PlanB => (DecisionKind::Question, Signal::Bad),
        InboxKind::Framing => (DecisionKind::Scoping, Signal::Warn),
        InboxKind::Merge => (DecisionKind::Delivery, Signal::Warn),
        // A question parked by a session nobody attends.
        InboxKind::Question => (DecisionKind::Question, Signal::Good),
        // A call to approve is never parked: it waits for a person in its session.
        InboxKind::Permission => return None,
    };
    let title = match entry.kind {
        InboxKind::PlanB => "Subscription refused for this client: how to continue?".to_owned(),
        InboxKind::Escalation => format!(
            "Session stuck: hand it to {}?",
            question["model"].as_str().unwrap_or("the strong model")
        ),
        InboxKind::Notice => {
            let notice = text(pick("notice")).unwrap_or_default();
            match question["file"].as_str() {
                Some(file) => format!("{notice} `{file}`").trim().to_owned(),
                None => notice,
            }
        }
        _ => text(pick("title"))
            .or_else(|| text(pick("question")))
            .unwrap_or_else(|| entry.kind.as_str().to_owned()),
    };
    let mut options: Vec<String> = match entry.kind {
        InboxKind::Notice => vec!["Seen".to_owned()],
        InboxKind::Escalation => vec![HAND_OFF.to_owned(), LEAVE.to_owned()],
        InboxKind::PlanB => question["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(super::plan_b::label)
            .collect(),
        _ => pick("options")
            .and_then(|options| options.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(label)
            .collect(),
    };
    let recommended = match entry.kind {
        InboxKind::PlanB => entry.recommendation.as_ref().and_then(super::plan_b::label),
        _ => entry.recommendation.as_ref().and_then(label),
    };
    if let Some(recommended) = recommended {
        options.retain(|option| *option != recommended);
        options.insert(0, recommended);
    }
    let detail = match kind {
        DecisionKind::Budget => Detail::Budget {
            accounts: Vec::new(),
        },
        DecisionKind::Scoping => Detail::Scoping {
            questions: vec![Question {
                text: title.clone(),
                options: options.clone(),
            }],
        },
        _ if entry.kind == InboxKind::Notice => {
            let file = question["file"].as_str().map(str::to_owned);
            Detail::Notice {
                text: text(pick("notice")).unwrap_or_default(),
                download: file
                    .as_ref()
                    .map(|_| format!("/api/attachment?id={}", entry.id)),
                file,
            }
        }
        _ => Detail::Question {
            question: Question {
                text: title.clone(),
                options: options.clone(),
            },
        },
    };
    Some(Decision {
        id: format!("{INBOX}/{}", entry.id),
        kind,
        title,
        context: text(pick("context"))
            .or_else(|| text(pick("brief")))
            .unwrap_or_else(|| entry.project.clone()),
        impact: 50,
        impact_label: String::new(),
        signal,
        estimate_secs: 0,
        created_at: entry.created_at / 1000,
        action: options.first().cloned().unwrap_or_default(),
        objective: None,
        project: Some(entry.project.clone()),
        outside_envelope: !entry.reversible && entry.kind != InboxKind::Notice,
        detail,
    })
}

/// The answer the person gives an entry of the inbox: `{choice, text}` as the channels give it,
/// or, to a parked question, the option picked for each question (or the note written instead).
fn inbox_answer(
    entry: &tmrw_core::InboxEntry,
    choice: Option<String>,
    note: Option<String>,
) -> serde_json::Value {
    let note = note.filter(|note| !note.trim().is_empty());
    if entry.kind == tmrw_core::InboxKind::Question {
        let replies = entry.question["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|question| {
                let text = question["question"].as_str()?.to_owned();
                let reply = match (&note, &choice) {
                    (Some(note), _) => tmrw_tools::Reply::Wrote(note.clone()),
                    (None, Some(choice)) => tmrw_tools::Reply::Picked(vec![choice.clone()]),
                    (None, None) => tmrw_tools::Reply::Picked(vec![
                        question["options"][0]["label"].as_str()?.to_owned(),
                    ]),
                };
                Some((text, reply))
            })
            .collect();
        let answer = tmrw_tools::Answer::Replied {
            replies,
            notes: BTreeMap::new(),
        };
        return serde_json::to_value(answer).unwrap_or_default();
    }
    let mut answer = serde_json::Map::new();
    if let Some(choice) = choice {
        answer.insert("choice".into(), choice.into());
    }
    if let Some(text) = note {
        answer.insert("text".into(), text.into());
    }
    serde_json::Value::Object(answer)
}

/// The requests the session waits on, as decisions of the Vue.
fn decisions(session: &str, projection: &SessionProjection, now: i64) -> Vec<Decision> {
    let head = projection.head();
    let decision = |request: &str, kind, title: String, action: String, detail, signal| Decision {
        id: format!("{session}/{request}"),
        kind,
        title,
        context: head.title.clone(),
        impact: 50,
        impact_label: String::new(),
        signal,
        estimate_secs: 0,
        created_at: now,
        action,
        objective: None,
        project: Some(head.project.clone()),
        outside_envelope: false,
        detail,
    };
    let mut list: Vec<Decision> = projection
        .permissions()
        .iter()
        .map(|p| {
            let mut d = decision(
                &p.id,
                DecisionKind::Permission,
                format!("{} : {}", p.tool, p.summary),
                "Allow".to_owned(),
                Detail::Permission {
                    command: p.summary.clone(),
                    note: p.caution.clone().unwrap_or_else(|| p.reason.clone()),
                    proposal: None,
                },
                if p.irreversible {
                    Signal::Bad
                } else {
                    Signal::Warn
                },
            );
            d.outside_envelope = p.irreversible;
            d
        })
        .collect();
    list.extend(projection.asks().iter().filter_map(|ask| {
        let first = ask.questions.first()?;
        Some(decision(
            &ask.id,
            DecisionKind::Question,
            first.question.clone(),
            first
                .options
                .first()
                .map(|o| o.label.clone())
                .unwrap_or_default(),
            Detail::Question {
                question: Question {
                    text: first.question.clone(),
                    options: first.options.iter().map(|o| o.label.clone()).collect(),
                },
            },
            Signal::Good,
        ))
    }));
    list
}

/// The page of a session from its card: its head, before its events.
/// The page of a session the daemon hears of: what it already said, from the journal, when it
/// started before the page (a terminal session, or any session after a restart of the daemon).
fn page(card: &Card, journal: &Path) -> SessionProjection {
    let messages = tmrw_store::Journal::open(journal)
        .ok()
        .map(|journal| journaled(&journal, &card.id))
        .unwrap_or_default();
    if messages.is_empty() {
        return blank_page(card);
    }
    let mut identity = identity(card);
    let called = last_model(journal, &card.id);
    if !called.is_empty() {
        identity.model = called;
    }
    SessionProjection::replay(identity, &messages, false)
}

/// The messages of the session `id` as its page tells them: a row holds the blocks of a message
/// under its role; what tmrw adds for the model alone (system messages, `<system-reminder>`
/// blocks) is no prompt of the person.
fn journaled(journal: &tmrw_store::Journal, id: &str) -> Vec<tmrw_provider::Message> {
    journal
        .messages(id)
        .unwrap_or_default()
        .into_iter()
        .filter(|row| row.role != tmrw_provider::Role::System)
        .filter_map(|row| {
            let content: Vec<tmrw_provider::ContentBlock> = serde_json::from_str(&row.json).ok()?;
            let content: Vec<_> = content
                .into_iter()
                .filter(|block| {
                    !matches!(block, tmrw_provider::ContentBlock::Text { text, .. }
                        if text.trim_start().starts_with("<system-reminder>"))
                })
                .collect();
            (!content.is_empty()).then_some(tmrw_provider::Message {
                role: row.role,
                content,
            })
        })
        .collect()
}

/// The page of the session `id` from the journal alone, ended; none when the journal lacks it.
fn archived_page(path: &Path, id: &str) -> Option<SessionProjection> {
    let journal = tmrw_store::Journal::open(path).ok()?;
    if !journal.has_session(id).ok()? {
        return None;
    }
    let messages = journaled(&journal, id);
    let title = journal
        .title(id, tmrw_store::TitleKind::Custom)
        .ok()
        .flatten()
        .or_else(|| journal.title(id, tmrw_store::TitleKind::Ai).ok().flatten())
        .unwrap_or_else(|| id.to_owned());
    let identity = SessionIdentity {
        id: SessionId(id.to_owned()),
        title,
        project: String::new(),
        account: String::new(),
        model: journal.last_model(id).ok().flatten().unwrap_or_default(),
        host: String::new(),
        worktree: String::new(),
        journal: String::new(),
        permission: PermissionMode::Ask,
        started_at: 0,
        classifier: None,
        version: super::protocol::VERSION.to_owned(),
    };
    Some(SessionProjection::replay(identity, &messages, true))
}

/// The model a worker was started on: its `--model`, else the default of the daemon.
fn started_model(args: &[String]) -> String {
    args.iter()
        .position(|arg| arg == "--model")
        .and_then(|at| args.get(at + 1).cloned())
        .unwrap_or_else(tmrw_config::default_model)
}

/// The model the session last called, from its journal; empty before its first call.
fn last_model(journal: &Path, id: &str) -> String {
    tmrw_store::Journal::open(journal)
        .ok()
        .and_then(|journal| journal.last_model(id).ok().flatten())
        .unwrap_or_default()
}

fn blank_page(card: &Card) -> SessionProjection {
    SessionProjection::new(identity(card))
}

fn identity(card: &Card) -> SessionIdentity {
    SessionIdentity {
        id: SessionId(card.id.clone()),
        title: card.name.clone(),
        project: card.cwd.display().to_string(),
        account: super::quota::account_flag(&card.args).unwrap_or_default(),
        model: started_model(&card.args),
        host: String::new(),
        worktree: String::new(),
        journal: String::new(),
        permission: PermissionMode::Ask,
        started_at: card.started as i64,
        classifier: tmrw_config::Dirs::from_env()
            .ok()
            .and_then(|dirs| crate::session::auto_classifier_unavailable(dirs.config())),
        version: super::protocol::VERSION.to_owned(),
    }
}

/// The quiet hours of `channels.quietHours` in the user file, 22:00 to 08:00 unless set.
fn quiet_hours() -> Option<QuietHours> {
    let default = QuietHours {
        from: 22 * 60,
        to: 8 * 60,
    };
    let Ok(dirs) = tmrw_config::Dirs::from_env() else {
        return Some(default);
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    match tmrw_config::Config::load(&cwd, dirs.config()).channels() {
        Ok(channels) => channels.quiet.map(|(from, to)| QuietHours { from, to }),
        Err(_) => Some(default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_on_a_host_is_listed_with_its_host_and_reviewed_with_the_diff_of_its_host() {
        let away = super::super::routing::Away {
            id: "s1".into(),
            host: "big".into(),
            project: "/p/code".into(),
            copy: "/srv/code".into(),
            branch: "tmrw/s1".into(),
            diff: "+two\n".into(),
            ..Default::default()
        };
        let row = away_row(&away);
        assert_eq!(row.host.as_deref(), Some("big"));
        assert_eq!(
            (row.project.as_str(), row.branch.as_str()),
            ("/p/code", "tmrw/s1")
        );
        assert_eq!(row.state, SessionState::Working);
        let detail = away_page(&away).detail();
        assert_eq!(detail.head.host, "big");
        assert_eq!(
            detail.diff.map(|diff| diff.patch).as_deref(),
            Some("+two\n")
        );
    }

    #[test]
    fn the_autonomy_chosen_in_the_composer_sets_the_permission_mode_of_the_session() {
        let mut session = tmrw_web_types::NewSession {
            text: "x".to_owned(),
            project: "/p".to_owned(),
            objective: None,
            autonomy: Autonomy::Cautious,
            account: None,
            model: Some("m".to_owned()),
            effort: None,
            agent: None,
            budget_cents: None,
            new_worktree: false,
            when: tmrw_web_types::StartWhen::Now,
            attachments: Vec::new(),
            host: None,
        };
        assert_eq!(
            start_args(&session),
            ["--permission-mode=default", "--model=m"]
        );
        session.autonomy = Autonomy::Balanced;
        assert_eq!(start_args(&session)[0], "--permission-mode=acceptEdits");
        session.autonomy = Autonomy::Autonomous;
        assert_eq!(
            start_args(&session)[0],
            "--permission-mode=bypassPermissions"
        );
    }

    #[test]
    fn a_project_shows_the_autonomy_its_settings_set() {
        let user = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let load = || tmrw_config::Config::load(project.path(), user.path());
        assert_eq!(autonomy_of(&load()), Autonomy::Cautious);
        std::fs::write(
            user.path().join("tmrw.jsonc"),
            r#"{"autonomy": "autonomous"}"#,
        )
        .unwrap();
        assert_eq!(autonomy_of(&load()), Autonomy::Autonomous);
    }

    fn waiting(session: &str) -> Decision {
        Decision {
            id: format!("{session}/r1"),
            kind: DecisionKind::Permission,
            title: "Bash : rm -rf target".to_owned(),
            context: String::new(),
            impact: 50,
            impact_label: String::new(),
            signal: Signal::Warn,
            estimate_secs: 0,
            created_at: 0,
            action: "Allow".to_owned(),
            objective: None,
            project: None,
            outside_envelope: false,
            detail: Detail::Permission {
                command: "rm -rf target".to_owned(),
                note: String::new(),
                proposal: None,
            },
        }
    }

    #[test]
    fn a_snoozed_decision_leaves_the_vue_and_comes_back_when_its_time_is_up() {
        let mut vue = Vue::default();
        vue.rows.insert(
            "s1".to_owned(),
            serde_json::from_value(serde_json::json!({
                "id": "s1", "title": "t", "project": "/p", "branch": "main",
                "state": "waiting", "status": "", "account": "", "started_at": 0,
                "ended_at": null, "objective": null, "ticket": null, "segments": []
            }))
            .unwrap(),
        );
        vue.decide("s1", vec![waiting("s1")]);
        let removed = vue.snooze("s1/r1").unwrap();
        assert!(matches!(&removed[0].change, Change::DecisionRemove { id } if id == "s1/r1"));
        assert!(vue.decisions.is_empty());
        vue.decide("s1", vec![waiting("s1")]);
        assert!(
            vue.decisions.is_empty(),
            "the session asks again, it stays aside"
        );
        assert!(vue.wake().is_empty());

        vue.snoozed.get_mut("s1/r1").unwrap().0 = std::time::Instant::now();
        let back = vue.wake();
        assert!(matches!(&back[0], Change::DecisionUpsert { value } if value.id == "s1/r1"));
        assert!(vue.decisions.contains_key("s1/r1"));
        assert!(vue.snooze("absent").is_none());
    }
}

#[cfg(test)]
mod inbox_tests {
    use super::*;
    use serde_json::json;
    use tmrw_core::{InboxEntry, InboxKind, InboxState, SessionId};

    fn entry(
        kind: InboxKind,
        question: serde_json::Value,
        recommendation: Option<serde_json::Value>,
    ) -> InboxEntry {
        InboxEntry {
            id: "e1".to_owned(),
            session: SessionId("s1".to_owned()),
            project: "/p".to_owned(),
            kind,
            question,
            recommendation,
            reversible: false,
            due_at: None,
            state: InboxState::Pending,
            answer: None,
            settled_by: None,
            created_at: 5_000,
            updated_at: 5_000,
        }
    }

    #[test]
    fn a_merge_left_to_a_person_waits_under_deliveries() {
        let merge = entry(
            InboxKind::Merge,
            json!({ "text": "Merge the PR of \"x\"? It adds a dependency." }),
            Some(json!("merge")),
        );
        assert_eq!(inbox_decision(&merge).unwrap().kind, DecisionKind::Delivery);
    }

    #[test]
    fn the_entries_of_the_inbox_are_decisions_of_the_vue_with_the_recommended_choice_first() {
        let escalation = entry(
            InboxKind::Escalation,
            json!({"rung": "handoff", "model": "opus", "ticket": "#12", "brief": "State: stuck."}),
            Some(json!({"model": "opus", "handoff": true})),
        );
        let decision = inbox_decision(&escalation).unwrap();
        assert_eq!(decision.id, "inbox/e1");
        assert_eq!(decision.title, "Session stuck: hand it to opus?");
        assert_eq!(decision.context, "State: stuck.");
        assert_eq!(decision.action, "Hand off");
        assert_eq!(decision.created_at, 5);
        assert!(decision.outside_envelope);
        let Detail::Question { question } = decision.detail else {
            panic!("an escalation is a question");
        };
        assert_eq!(question.options, ["Hand off", "Leave"]);

        let notice = entry(
            InboxKind::Notice,
            json!({"notice": "Le rapport", "file": "/p/rapport.pdf"}),
            None,
        );
        let decision = inbox_decision(&notice).unwrap();
        assert_eq!(decision.title, "Le rapport `/p/rapport.pdf`");
        assert_eq!(decision.action, "Seen");
        assert_eq!(
            decision.detail,
            Detail::Notice {
                text: "Le rapport".to_owned(),
                file: Some("/p/rapport.pdf".to_owned()),
                download: Some("/api/attachment?id=e1".to_owned()),
            }
        );
        assert!(!decision.outside_envelope);

        let asked = entry(
            InboxKind::Question,
            json!({"questions": [{"question": "Quelle base ?", "header": "Base",
                "options": [{"label": "SQLite"}, {"label": "Postgres"}]}]}),
            None,
        );
        let decision = inbox_decision(&asked).unwrap();
        assert_eq!(decision.title, "Quelle base ?");
        assert_eq!(decision.action, "SQLite");
        let answer = inbox_answer(&asked, Some("Postgres".to_owned()), None);
        let answer: tmrw_tools::Answer = serde_json::from_value(answer).unwrap();
        let tmrw_tools::Answer::Replied { replies, .. } = answer else {
            panic!("a question is replied");
        };
        assert_eq!(
            replies["Quelle base ?"],
            tmrw_tools::Reply::Picked(vec!["Postgres".to_owned()])
        );
        let channel = inbox_answer(
            &escalation,
            Some("retry".to_owned()),
            Some("vite".to_owned()),
        );
        assert_eq!(channel, json!({"choice": "retry", "text": "vite"}));
    }
    #[test]
    fn a_worker_runs_on_its_model_option_else_the_default() {
        let args = ["--model".to_owned(), "demo/model".to_owned()];
        assert_eq!(started_model(&args), "demo/model");
        assert_eq!(started_model(&[]), tmrw_config::default_model());
    }

    #[test]
    fn a_session_only_the_journal_knows_opens_ended_in_read_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.db");
        assert!(archived_page(&path, "gone").is_none());
        let journal = tmrw_store::Journal::open(&path).unwrap();
        journal.open_session("gone", "/work").unwrap();
        journal
            .append(
                "gone",
                &tmrw_provider::SharedMessage::new(&tmrw_provider::Message {
                    role: tmrw_provider::Role::User,
                    content: vec![tmrw_provider::ContentBlock::text("fix it")],
                }),
            )
            .unwrap();
        journal
            .record_turn_usage("gone", "demo/model", &tmrw_provider::Usage::default())
            .unwrap();
        let detail = archived_page(&path, "gone").unwrap().detail();
        assert_eq!(detail.head.model, "demo/model");
        assert!(matches!(
            detail.head.state,
            SessionState::Done | SessionState::Failed
        ));
    }
}
