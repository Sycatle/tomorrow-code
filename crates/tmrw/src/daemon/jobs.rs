//! The sessions the daemon knows. A background session is a `tmrw` worker in a pseudo-terminal
//! that the daemon owns, with a ring of its output and a card in the jobs folder, written by the
//! daemon alone. An interactive session in the foreground only announces its state on the
//! control channel and is forgotten when the channel closes.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tmrw_core::{Inbox, InboxKind, Parked, SessionId, WaitingSession};
use tokio::sync::{broadcast, mpsc, watch};

use super::guard::{self, Adopted, Guardian};
use super::protocol::{REFUSED, RpcError};
use super::pty::Pty;

/// How often a session says it is alive.
pub const BEAT_EVERY: Duration = Duration::from_secs(5);
/// A session that did not say so for this long "isn't responding".
const BEAT_LOST: Duration = Duration::from_secs(15);
/// What the ring of a worker keeps of its terminal output.
const RING: usize = 256 * 1024;
/// How long a worker has to end after SIGTERM before SIGKILL.
const TERM_WAIT: Duration = Duration::from_secs(5);
/// Consecutive crashes after which a session is not started again (worker_crash_loop).
const MAX_CRASHES: u32 = 3;
/// Room of the news feed; a listener further behind loses some and says so.
const NEWS: usize = 4096;
const CRASH_LOOP: &str = "worker crashed repeatedly; use respawn to try again";
/// What a worker is told when it takes a session over in the middle of a turn: recovered after
/// a crash, or handed over by a screen that closed (`/background`).
pub(super) const CONTINUE: &str = "Go on with what you were doing when I interrupted you.";
/// The terminal a worker starts in, until someone attaches.
const START_SIZE: (u16, u16) = (120, 40);

/// What a session is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Starting,
    Working,
    Waiting,
    Idle,
    Exited,
    /// No beat for a while (ENORESPONSE); never stored, only shown.
    Unresponsive,
}

impl JobState {
    /// The answer to the OSC 7501 of the terminal that attaches: what the session does now.
    pub fn osc_7501(self) -> String {
        let state = match self {
            Self::Starting | Self::Working => "working",
            Self::Waiting => "waiting",
            Self::Idle | Self::Exited | Self::Unresponsive => "idle",
        };
        format!("\x1b]7501;state={state}\x07")
    }

    fn running(self) -> bool {
        self != Self::Exited
    }
}

/// Where a session runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Background,
    Interactive,
}

/// The card of a session: what `tmrw agents --json` lists and what the jobs folder keeps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub id: String,
    pub name: String,
    pub cwd: PathBuf,
    pub pid: Option<u32>,
    pub kind: Kind,
    pub state: JobState,
    #[serde(default)]
    pub waiting_for: Option<String>,
    pub crashes: u32,
    pub started: u64,
    pub updated: u64,
    /// The options the worker was started with, for `respawn`; kept in the file only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
}

impl Card {
    /// The card as the clients see it.
    pub fn public(&self) -> Value {
        let mut value = json!(self);
        if let Some(map) = value.as_object_mut() {
            map.remove("args");
        }
        value
    }
}

/// How to start a worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Launch {
    /// The id of the session the worker runs.
    pub id: String,
    pub name: Option<String>,
    pub cwd: PathBuf,
    /// The `tmrw` that starts it.
    pub exe: PathBuf,
    /// The options of the client, without the prompt, `--bg`, `--resume` and `--session-id`.
    pub args: Vec<String>,
    pub prompt: Option<String>,
    pub env: Vec<(String, String)>,
    /// The session to continue; the same as `id` to go on under it.
    pub resume_from: Option<String>,
}

impl Launch {
    /// `--{flag}={value}` in place of the value the flag had, if any.
    fn set_flag(&mut self, flag: &str, value: &str) {
        let prefix = format!("--{flag}=");
        self.args.retain(|arg| !arg.starts_with(&prefix));
        self.args.push(format!("{prefix}{value}"));
    }

    fn argv(&self) -> Vec<String> {
        let mut argv = Vec::new();
        match &self.resume_from {
            Some(from) if *from == self.id => argv.extend(["--resume".to_owned(), from.clone()]),
            Some(from) => argv.extend([
                "--resume".to_owned(),
                from.clone(),
                "--fork-session".to_owned(),
                "--session-id".to_owned(),
                self.id.clone(),
            ]),
            None => argv.extend(["--session-id".to_owned(), self.id.clone()]),
        }
        argv.extend(self.args.iter().cloned());
        if let Some(name) = &self.name {
            argv.extend(["--name".to_owned(), name.clone()]);
        }
        argv.extend(self.prompt.iter().cloned());
        argv
    }
}

/// What a session says of itself on the control channel.
#[derive(Debug, Clone, Deserialize)]
pub struct Report {
    pub id: String,
    pub state: JobState,
    #[serde(default)]
    pub waiting_for: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub pid: Option<u32>,
}

/// The output of a worker, as far back as the ring goes.
#[derive(Debug, Default)]
struct Ring(VecDeque<u8>);

impl Ring {
    fn push(&mut self, bytes: &[u8]) {
        self.0.extend(bytes);
        let over = self.0.len().saturating_sub(RING);
        self.0.drain(..over);
    }

    fn bytes(&self) -> Vec<u8> {
        self.0.iter().copied().collect()
    }
}

struct Worker {
    pty: Pty,
    pid: u32,
    ring: Arc<Mutex<Ring>>,
    output: broadcast::Sender<Arc<[u8]>>,
}

struct Job {
    card: Card,
    launch: Launch,
    worker: Option<Worker>,
    last_beat: Option<Instant>,
    stopping: bool,
    /// What the session was doing when the daemon went; set by `open`, taken by `recover`.
    lost: Option<JobState>,
}

impl Job {
    fn view(&self) -> Card {
        let mut card = self.card.clone();
        let lost = self
            .last_beat
            .is_some_and(|beat| beat.elapsed() > BEAT_LOST);
        if lost && card.state.running() {
            card.state = JobState::Unresponsive;
        }
        card
    }
}

struct Subscriber {
    session: Option<String>,
    sender: mpsc::UnboundedSender<String>,
    told: Vec<WaitingSession>,
}

#[derive(Default)]
struct Inner {
    jobs: HashMap<String, Job>,
    subscribers: HashMap<u64, Subscriber>,
    /// The interactive session each connection announced.
    owners: HashMap<u64, String>,
}

/// What an attached client gets: the screen so far, then the output as it comes.
pub struct Attachment {
    pub replay: Vec<u8>,
    pub output: broadcast::Receiver<Arc<[u8]>>,
    pub pty: Pty,
    pub card: Card,
}

/// The sessions of the daemon.
pub struct Jobs {
    dir: PathBuf,
    inner: Mutex<Inner>,
    /// Touched on each change of a card, for the web server's Vue.
    changed: watch::Sender<()>,
    /// Where the end of a background session is parked, once the daemon has a journal.
    ends: OnceLock<Inbox>,
    /// What the sessions do, event by event, for the web pages: `{id, event}` or `{id, prompt}`.
    news: broadcast::Sender<Value>,
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn refusal(message: impl Into<String>) -> RpcError {
    RpcError::new(REFUSED, message)
}

impl Jobs {
    /// The sessions the folder remembers: a worker that was running when the daemon went is
    /// exited now.
    pub fn open(dir: PathBuf) -> Arc<Self> {
        let jobs = Arc::new(Self {
            dir,
            inner: Mutex::default(),
            changed: watch::channel(()).0,
            ends: OnceLock::new(),
            news: broadcast::channel(NEWS).0,
        });
        let entries = std::fs::read_dir(&jobs.dir).into_iter().flatten().flatten();
        let mut inner = jobs.lock();
        for entry in entries {
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(mut card) = serde_json::from_str::<Card>(&text) else {
                continue;
            };
            card.pid = None;
            if !card.cwd.is_dir() {
                let _ = std::fs::remove_file(entry.path());
                continue;
            }
            let mut lost = None;
            if card.state.running() {
                if card.kind == Kind::Background {
                    lost = Some(card.state);
                }
                card.state = JobState::Exited;
            }
            let launch = Launch {
                id: card.id.clone(),
                name: None,
                cwd: card.cwd.clone(),
                exe: std::env::current_exe().unwrap_or_default(),
                args: card.args.clone(),
                prompt: None,
                env: std::env::vars().collect(),
                resume_from: Some(card.id.clone()),
            };
            inner.jobs.insert(
                card.id.clone(),
                Job {
                    card,
                    launch,
                    worker: None,
                    last_beat: None,
                    stopping: false,
                    lost,
                },
            );
        }
        drop(inner);
        jobs
    }

    /// Starts again the background sessions the daemon left running: the worker goes on from the
    /// journal, the calls in flight are closed as interrupted by the history repair and the shell
    /// commands are not run again. A session that crashed [`MAX_CRASHES`] times in a row stays
    /// exited.
    pub fn recover(self: &Arc<Self>) {
        let lost: Vec<(String, JobState)> = self
            .lock()
            .jobs
            .iter_mut()
            .filter_map(|(id, job)| job.lost.take().map(|state| (id.clone(), state)))
            .collect();
        for (id, state) in lost {
            if self.adopt(&id, state) {
                continue;
            }
            let launch = {
                let mut inner = self.lock();
                let Some(job) = inner.jobs.get_mut(&id) else {
                    continue;
                };
                job.card.crashes += 1;
                if job.card.crashes >= MAX_CRASHES {
                    job.card.waiting_for = Some(CRASH_LOOP.to_owned());
                    job.card.updated = now();
                    self.write_card(&job.card);
                    continue;
                }
                let mut launch = job.launch.clone();
                launch.prompt = matches!(state, JobState::Starting | JobState::Working)
                    .then(|| CONTINUE.to_owned());
                launch
            };
            if let Err(error) = self.spawn(launch) {
                tracing::warn!("cannot recover {id}: {error:?}");
            }
        }
    }

    /// Takes back the worker of `id` from its guardian, which kept it while no daemon ran: the
    /// session goes on where it was. A worker that ended meanwhile is exited with its end.
    /// `false` when there is no guardian to ask: the session is started again.
    fn adopt(self: &Arc<Self>, id: &str, state: JobState) -> bool {
        let guardian = Guardian::of(&self.dir, id);
        let adopted = match guardian.adopt() {
            Ok(adopted) => adopted,
            Err(_) => {
                let Some(success) = guardian.ended() else {
                    return false;
                };
                guardian.clean();
                let mut inner = self.lock();
                if let Some(job) = inner.jobs.get_mut(id) {
                    job.card.updated = now();
                    if success {
                        job.card.crashes = 0;
                    } else {
                        job.card.crashes += 1;
                    }
                    self.notice_end(&job.card, success);
                    self.write_card(&job.card);
                }
                self.broadcast(&mut inner);
                return true;
            }
        };
        let pid = adopted.pid;
        let worker = match self.take_over(id, guardian, adopted) {
            Ok(worker) => worker,
            Err(error) => {
                tracing::warn!("cannot adopt the worker of {id}: {error}");
                return false;
            }
        };
        let mut inner = self.lock();
        if let Some(job) = inner.jobs.get_mut(id) {
            job.worker = Some(worker);
            job.card.pid = Some(pid);
            job.card.state = state;
            job.card.updated = now();
            self.write_card(&job.card);
        }
        self.broadcast(&mut inner);
        true
    }

    /// What a session did, as it said it; nobody may listen.
    pub fn news(&self, params: Value) {
        if self.news.receiver_count() > 0 {
            let _ = self.news.send(params);
        }
    }

    /// The news of the sessions, from now on.
    pub fn follow_news(&self) -> broadcast::Receiver<Value> {
        self.news.subscribe()
    }

    /// Hands `command` to the session `id` over its control channel; `false` when it has none.
    pub fn command(&self, id: &str, command: &tmrw_core::Command) -> bool {
        let line = json!({
            "jsonrpc": "2.0",
            "method": "command",
            "params": { "command": command },
        })
        .to_string();
        self.lock()
            .subscribers
            .values()
            .find(|subscriber| subscriber.session.as_deref() == Some(id))
            .is_some_and(|subscriber| subscriber.sender.send(line).is_ok())
    }

    /// Wakes on each change of a card.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session `query` names: a prefix of its id, or a part of its name.
    ///
    /// # Errors
    /// No session matches, or several do.
    pub fn resolve(&self, query: &str) -> Result<String, RpcError> {
        let inner = self.lock();
        resolve_in(&inner, query)
    }

    /// Starts a worker for `launch`.
    ///
    /// # Errors
    /// The session runs already, or the worker cannot start.
    pub fn spawn(self: &Arc<Self>, launch: Launch) -> Result<Card, RpcError> {
        let mut inner = self.lock();
        if inner
            .jobs
            .get(&launch.id)
            .is_some_and(|job| job.worker.is_some())
        {
            return Err(refusal(format!(
                "session {} is already running",
                short(&launch.id)
            )));
        }
        let crashes = inner.jobs.get(&launch.id).map_or(0, |job| job.card.crashes);
        let started = inner
            .jobs
            .get(&launch.id)
            .map_or_else(now, |job| job.card.started);
        let name = launch
            .name
            .clone()
            .or_else(|| inner.jobs.get(&launch.id).map(|job| job.card.name.clone()))
            .unwrap_or_else(|| short(&launch.id).to_owned());
        let worker = self.start_worker(&launch)?;
        let card = Card {
            id: launch.id.clone(),
            name,
            cwd: launch.cwd.clone(),
            pid: Some(worker.pid),
            kind: Kind::Background,
            state: JobState::Starting,
            waiting_for: None,
            crashes,
            started,
            updated: now(),
            args: launch.args.clone(),
        };
        self.write_card(&card);
        inner.jobs.insert(
            launch.id.clone(),
            Job {
                card: card.clone(),
                launch,
                worker: Some(worker),
                last_beat: None,
                stopping: false,
                lost: None,
            },
        );
        self.broadcast(&mut inner);
        Ok(card)
    }

    fn start_worker(self: &Arc<Self>, launch: &Launch) -> Result<Worker, RpcError> {
        let mut env = launch.env.clone();
        env.retain(|(name, _)| name != "TMRW_JOB_ID");
        env.push(("TMRW_JOB_ID".to_owned(), launch.id.clone()));
        if !env.iter().any(|(name, _)| name == "TERM") {
            env.push(("TERM".to_owned(), "xterm-256color".to_owned()));
        }
        let guardian = Guardian::of(&self.dir, &launch.id);
        let (adopted, mut process) = guardian
            .start(&launch.exe, &launch.argv(), &launch.cwd, &env, START_SIZE)
            .map_err(|error| refusal(format!("cannot start the session: {error}")))?;
        // The guardian outlives a daemon that goes; while this one runs, it reaps it.
        tokio::spawn(async move {
            let _ = process.wait().await;
        });
        self.take_over(&launch.id, guardian, adopted)
            .map_err(|error| refusal(format!("cannot start the session: {error}")))
    }

    /// Reads the terminal a guardian handed over, and waits for the end it tells.
    fn take_over(
        self: &Arc<Self>,
        id: &str,
        guardian: Guardian,
        adopted: Adopted,
    ) -> std::io::Result<Worker> {
        let Adopted {
            master,
            pid,
            replay,
            link,
        } = adopted;
        let pty = Pty::from_master(master)?;
        let mut ring = Ring::default();
        ring.push(&replay);
        let ring = Arc::new(Mutex::new(ring));
        let (output, _) = broadcast::channel(256);
        let reading = pty.clone();
        let (ring_for_reader, output_for_reader) = (ring.clone(), output.clone());
        tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            while let Ok(read) = reading.read(&mut buf).await {
                if read == 0 {
                    break;
                }
                ring_for_reader
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(&buf[..read]);
                let _ = output_for_reader.send(Arc::from(&buf[..read]));
            }
        });
        let jobs = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let success = guard::wait_end(link, guardian.clone()).await;
            guardian.clean();
            jobs.exited(&id, pid, success);
        });
        Ok(Worker {
            pty,
            pid,
            ring,
            output,
        })
    }

    /// The end of a background session parks a notice in `inbox`.
    pub fn notify_ends(&self, inbox: Inbox) {
        let _ = self.ends.set(inbox);
    }

    fn notice_end(&self, card: &Card, success: bool) {
        let Some(inbox) = self.ends.get().cloned() else {
            return;
        };
        let what = if success { "finished" } else { "failed" };
        let notice = format!("Background session {} {what}.", card.name);
        let parked = Parked {
            session: SessionId(card.id.clone()),
            project: card.cwd.to_string_lossy().into_owned(),
            kind: InboxKind::Notice,
            question: json!({"notice": notice}),
            recommendation: None,
            reversible: false,
        };
        tokio::spawn(async move {
            let _ = inbox.park(parked).await;
        });
    }

    fn exited(&self, id: &str, pid: u32, success: bool) {
        let mut inner = self.lock();
        if let Some(job) = inner.jobs.get_mut(id)
            && job.worker.as_ref().is_some_and(|worker| worker.pid == pid)
        {
            job.worker = None;
            job.card.pid = None;
            job.card.state = JobState::Exited;
            job.card.waiting_for = None;
            job.card.updated = now();
            if success {
                job.card.crashes = 0;
            } else if !job.stopping {
                job.card.crashes += 1;
            }
            if job.card.kind == Kind::Background && !job.stopping {
                self.notice_end(&job.card, success);
            }
            job.stopping = false;
            self.write_card(&job.card);
        }
        self.broadcast(&mut inner);
    }

    /// The sessions, the newest first.
    pub fn list(&self) -> Vec<Card> {
        let mut cards: Vec<Card> = self.lock().jobs.values().map(Job::view).collect();
        cards.sort_by(|a, b| b.started.cmp(&a.started).then(a.id.cmp(&b.id)));
        cards
    }

    /// The recent terminal output of a session, as text.
    ///
    /// # Errors
    /// No such session.
    pub fn logs(&self, id: &str) -> Result<String, RpcError> {
        let inner = self.lock();
        let job = inner
            .jobs
            .get(id)
            .ok_or_else(|| refusal("no such session"))?;
        let bytes = job.worker.as_ref().map_or_else(Vec::new, |worker| {
            worker
                .ring
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .bytes()
        });
        Ok(plain(&bytes))
    }

    /// Types `text` and Enter into the terminal of a session, as a person attached would.
    ///
    /// # Errors
    /// No such session, no worker, or the terminal is closed.
    pub async fn reply(&self, id: &str, text: &str) -> Result<(), RpcError> {
        let pty = {
            let inner = self.lock();
            let job = inner
                .jobs
                .get(id)
                .ok_or_else(|| refusal("no such session"))?;
            let worker = job
                .worker
                .as_ref()
                .ok_or_else(|| refusal("session has exited"))?;
            worker.pty.clone()
        };
        let mut bytes = text.replace(['\r', '\n'], " ").into_bytes();
        bytes.push(b'\r');
        pty.write_all(&bytes)
            .await
            .map_err(|error| refusal(error.to_string()))
    }

    /// Ends the worker of a session; its conversation stays in the journal.
    ///
    /// # Errors
    /// No such session.
    pub fn stop(self: &Arc<Self>, id: &str) -> Result<Card, RpcError> {
        let mut inner = self.lock();
        let job = inner
            .jobs
            .get_mut(id)
            .ok_or_else(|| refusal("no such session"))?;
        if let Some(worker) = &job.worker {
            job.stopping = true;
            terminate(worker.pid, self.clone(), id.to_owned());
        }
        Ok(job.view())
    }

    /// Gives the session another name on its card.
    ///
    /// # Errors
    /// No such session.
    pub fn rename(&self, id: &str, name: &str) -> Result<(), RpcError> {
        let mut inner = self.lock();
        let job = inner
            .jobs
            .get_mut(id)
            .ok_or_else(|| refusal("no such session"))?;
        job.card.name = name.to_owned();
        let card = job.card.clone();
        self.write_card(&card);
        self.broadcast(&mut inner);
        Ok(())
    }

    /// Removes an exited session from the list.
    ///
    /// # Errors
    /// The session still runs.
    pub fn remove(&self, id: &str) -> Result<Card, RpcError> {
        let mut inner = self.lock();
        if inner.jobs.get(id).is_some_and(|job| job.worker.is_some()) {
            return Err(refusal(format!(
                "session {} is still running. Run tmrw stop {} first.",
                short(id),
                short(id)
            )));
        }
        let job = inner
            .jobs
            .remove(id)
            .ok_or_else(|| refusal("no such session"))?;
        let _ = std::fs::remove_file(self.dir.join(format!("{id}.json")));
        self.broadcast(&mut inner);
        Ok(job.card)
    }

    /// The ids of the sessions `respawn` restarts: the one named, or all that run.
    pub fn running(&self, only: Option<&str>) -> Vec<String> {
        let inner = self.lock();
        inner
            .jobs
            .values()
            .filter(|job| job.worker.is_some() && only.is_none_or(|id| job.card.id == id))
            .map(|job| job.card.id.clone())
            .collect()
    }

    /// Whether a session is in a turn: an update waits until none is.
    pub fn busy(&self) -> bool {
        self.lock().jobs.values().any(|job| {
            job.worker.is_some()
                && matches!(job.view().state, JobState::Starting | JobState::Working)
        })
    }

    /// Stops the worker of `id` if it runs and starts it again on `exe`, in the same session.
    ///
    /// # Errors
    /// No such session, or the worker cannot start.
    pub async fn respawn(self: &Arc<Self>, id: &str, exe: PathBuf) -> Result<Card, RpcError> {
        self.stop(id)?;
        for _ in 0..100 {
            if self
                .lock()
                .jobs
                .get(id)
                .is_none_or(|job| job.worker.is_none())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let mut launch = self
            .lock()
            .jobs
            .get(id)
            .ok_or_else(|| refusal("no such session"))?
            .launch
            .clone();
        launch.exe = exe;
        launch.prompt = None;
        launch.name = None;
        launch.resume_from = Some(id.to_owned());
        self.spawn(launch)
    }

    /// Starts the session again from its journal with `--{flag}={value}` in place of the value
    /// it had: another model, permission mode or account from its next turn on. Refused while a
    /// turn runs, which the restart would cut.
    ///
    /// # Errors
    /// No such session, or it is working.
    pub async fn relaunch_with(
        self: &Arc<Self>,
        id: &str,
        exe: PathBuf,
        flag: &str,
        value: &str,
    ) -> Result<Card, RpcError> {
        {
            let mut inner = self.lock();
            let job = inner
                .jobs
                .get_mut(id)
                .ok_or_else(|| refusal("no such session"))?;
            if matches!(job.view().state, JobState::Starting | JobState::Working) {
                return Err(refusal("the session is working: wait for its turn to end"));
            }
            job.launch.set_flag(flag, value);
        }
        self.respawn(id, exe).await
    }

    /// The screen of a session for a client that attaches, at the size of its terminal.
    ///
    /// # Errors
    /// No such session or it has exited.
    pub fn attach(&self, id: &str, (cols, rows): (u16, u16)) -> Result<Attachment, RpcError> {
        let inner = self.lock();
        let job = inner
            .jobs
            .get(id)
            .ok_or_else(|| refusal("no such session"))?;
        let name = short(id);
        let Some(worker) = &job.worker else {
            return Err(refusal(format!(
                "Session {name} has exited. `tmrw respawn {name}` restarts it (the conversation is saved)."
            )));
        };
        if job.view().state == JobState::Unresponsive {
            return Err(RpcError::refused("ENORESPONSE", "Session isn't responding"));
        }
        // Subscribe before the copy of the ring, so that nothing falls between the two.
        let output = worker.output.subscribe();
        let replay = worker
            .ring
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes();
        // A size that changes makes the program repaint: one row less first.
        let _ = worker.pty.resize(cols, rows.saturating_sub(1).max(1));
        let _ = worker.pty.resize(cols, rows);
        Ok(Attachment {
            replay,
            output,
            pty: worker.pty.clone(),
            card: job.view(),
        })
    }

    /// What a session says of itself: its state, kept with the time it changed.
    pub fn publish(&self, connection: u64, report: Report) {
        let mut inner = self.lock();
        let id = report.id.clone();
        if let Some(subscriber) = inner.subscribers.get_mut(&connection) {
            subscriber.session = Some(id.clone());
        }
        let job = inner.jobs.entry(id.clone()).or_insert_with(|| {
            let card = Card {
                id: id.clone(),
                name: report.name.clone().unwrap_or_else(|| short(&id).to_owned()),
                cwd: report.cwd.clone().unwrap_or_default(),
                pid: report.pid,
                kind: Kind::Interactive,
                state: report.state,
                waiting_for: None,
                crashes: 0,
                started: now(),
                updated: now(),
                args: Vec::new(),
            };
            Job {
                launch: Launch {
                    id: id.clone(),
                    name: None,
                    cwd: card.cwd.clone(),
                    exe: PathBuf::new(),
                    args: Vec::new(),
                    prompt: None,
                    env: Vec::new(),
                    resume_from: None,
                },
                card,
                worker: None,
                last_beat: None,
                stopping: false,
                lost: None,
            }
        });
        job.last_beat = Some(Instant::now());
        if job.card.state != report.state || job.card.waiting_for != report.waiting_for {
            job.card.state = report.state;
            job.card.waiting_for = report.waiting_for;
            job.card.updated = now();
            if job.card.kind == Kind::Background {
                self.write_card(&job.card);
            }
        }
        if job.card.kind == Kind::Interactive {
            inner.owners.insert(connection, id);
        }
        self.broadcast(&mut inner);
    }

    /// The session is alive.
    pub fn beat(&self, id: &str) {
        if let Some(job) = self.lock().jobs.get_mut(id) {
            job.last_beat = Some(Instant::now());
        }
    }

    /// A control channel opens: the sessions that wait come down it as they change.
    pub fn subscribe(&self, connection: u64) -> mpsc::UnboundedReceiver<String> {
        let (sender, receiver) = mpsc::unbounded_channel();
        let mut inner = self.lock();
        inner.subscribers.insert(
            connection,
            Subscriber {
                session: None,
                sender,
                told: Vec::new(),
            },
        );
        receiver
    }

    /// A connection ends: the interactive session it announced goes with it.
    pub fn disconnect(&self, connection: u64) {
        let mut inner = self.lock();
        inner.subscribers.remove(&connection);
        if let Some(id) = inner.owners.remove(&connection) {
            inner.jobs.remove(&id);
        }
        self.broadcast(&mut inner);
    }

    /// Tells each control channel the sessions that wait, others than its own, when it changed.
    fn broadcast(&self, inner: &mut Inner) {
        self.changed.send_replace(());
        let mut waiting: Vec<(&str, WaitingSession)> = inner
            .jobs
            .values()
            .filter(|job| job.card.state == JobState::Waiting)
            .map(|job| {
                (
                    job.card.id.as_str(),
                    WaitingSession::new(job.card.name.clone(), job.card.updated),
                )
            })
            .collect();
        waiting.sort_by_key(|(_, session)| session.since());
        let mut tells = Vec::new();
        for (connection, subscriber) in &inner.subscribers {
            if subscriber.session.is_none() {
                continue;
            }
            let others: Vec<WaitingSession> = waiting
                .iter()
                .filter(|(id, _)| Some(*id) != subscriber.session.as_deref())
                .map(|(_, session)| session.clone())
                .collect();
            if others != subscriber.told {
                tells.push((*connection, others));
            }
        }
        for (connection, others) in tells {
            if let Some(subscriber) = inner.subscribers.get_mut(&connection) {
                let line = json!({
                    "jsonrpc": "2.0",
                    "method": "waiting",
                    "params": { "sessions": others },
                });
                let _ = subscriber.sender.send(line.to_string());
                subscriber.told = others;
            }
        }
    }

    /// Ends the workers with the daemon, unless they are kept.
    pub async fn shutdown(self: &Arc<Self>, keep_workers: bool) {
        if keep_workers {
            return;
        }
        let ids = self.running(None);
        for id in &ids {
            let _ = self.stop(id);
        }
        for _ in 0..60 {
            if self.running(None).is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn write_card(&self, card: &Card) {
        self.changed.send_replace(());
        let write = || -> std::io::Result<()> {
            use std::io::Write;
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(&self.dir)?;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
            let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
            file.write_all(&serde_json::to_vec_pretty(card).map_err(std::io::Error::other)?)?;
            file.persist(self.dir.join(format!("{}.json", card.id)))
                .map_err(|error| error.error)?;
            Ok(())
        };
        if let Err(error) = write() {
            tracing::warn!("cannot write the card of {}: {error}", card.id);
        }
    }
}

fn resolve_in(inner: &Inner, query: &str) -> Result<String, RpcError> {
    let lower = query.to_lowercase();
    let hex = !lower.is_empty() && lower.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '-');
    let mut found: Vec<&Card> = inner
        .jobs
        .values()
        .map(|job| &job.card)
        .filter(|card| card.kind == Kind::Background)
        .filter(|card| {
            (hex && card.id.starts_with(&lower)) || card.name.to_lowercase().contains(&lower)
        })
        .collect();
    found.sort_by(|a, b| a.id.cmp(&b.id));
    match found.as_slice() {
        [] => Err(refusal(format!("No session matching \"{query}\""))),
        [card] => Ok(card.id.clone()),
        many => Err(refusal(format!(
            "\"{query}\" matches more than one session: {}. Use the id.",
            many.iter()
                .map(|card| format!("{} ({})", short(&card.id), card.name))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// The first 8 characters of an id: what the commands print and accept.
pub fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// SIGTERM now, SIGKILL if the worker is still the same one after a while.
fn terminate(pid: u32, jobs: Arc<Jobs>, id: String) {
    let Ok(raw) = i32::try_from(pid) else {
        return;
    };
    let target = Pid::from_raw(raw);
    let _ = kill(target, Signal::SIGTERM);
    tokio::spawn(async move {
        tokio::time::sleep(TERM_WAIT).await;
        let same = jobs
            .lock()
            .jobs
            .get(&id)
            .and_then(|job| job.worker.as_ref())
            .is_some_and(|worker| worker.pid == pid);
        if same {
            let _ = kill(target, Signal::SIGKILL);
        }
    });
}

/// The text of terminal output: escape sequences and control characters gone, a carriage return
/// that is not followed by a line feed a line break, blank runs shortened.
pub fn plain(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    for next in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    while let Some(next) = chars.next() {
                        if next == '\u{7}'
                            || (next == '\u{1b}' && chars.next_if_eq(&'\\').is_some())
                        {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(ch),
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
    }
    let mut lines: Vec<&str> = Vec::new();
    for line in out.lines().map(str::trim_end) {
        if line.is_empty() && lines.last().is_none_or(|last| last.is_empty()) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|last| last.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_drops_escapes_and_blank_runs() {
        let raw = b"\x1b[2J\x1b[1;31mhello\x1b[0m\r\n\x1b]0;title\x07\n\n\nworld\rtail\n";
        assert_eq!(plain(raw), "hello\n\nworld\ntail");
    }

    #[test]
    fn the_ring_keeps_the_end() {
        let mut ring = Ring::default();
        ring.push(&vec![b'a'; RING]);
        ring.push(b"bc");
        let bytes = ring.bytes();
        assert_eq!(bytes.len(), RING);
        assert!(bytes.ends_with(b"abc"));
    }

    fn card(id: &str, cwd: &std::path::Path, state: JobState, crashes: u32) -> Card {
        Card {
            id: id.to_owned(),
            name: id.to_owned(),
            cwd: cwd.to_owned(),
            pid: Some(4242),
            kind: Kind::Background,
            state,
            waiting_for: None,
            crashes,
            started: 1,
            updated: 1,
            args: Vec::new(),
        }
    }

    #[test]
    fn a_session_killed_with_the_daemon_is_exited_then_stops_after_the_crash_loop() {
        let dir = tempfile::tempdir().unwrap();
        let cards = dir.path().join("jobs");
        std::fs::create_dir_all(&cards).unwrap();
        let looping = card("looping", dir.path(), JobState::Working, MAX_CRASHES - 1);
        std::fs::write(
            cards.join("looping.json"),
            serde_json::to_vec(&looping).unwrap(),
        )
        .unwrap();
        let jobs = Jobs::open(cards);
        let listed = jobs.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].state, JobState::Exited);
        assert_eq!(listed[0].pid, None);
        jobs.recover();
        let after = jobs.list();
        assert_eq!(after[0].state, JobState::Exited);
        assert_eq!(after[0].crashes, MAX_CRASHES);
        assert_eq!(after[0].waiting_for.as_deref(), Some(CRASH_LOOP));
    }

    #[test]
    fn a_flag_set_again_replaces_the_value_it_had() {
        let mut launch = Launch {
            id: "s".to_owned(),
            name: None,
            cwd: PathBuf::from("/p"),
            exe: PathBuf::from("/bin/true"),
            args: vec!["--model=sonnet".to_owned(), "--effort=low".to_owned()],
            prompt: None,
            env: Vec::new(),
            resume_from: None,
        };
        launch.set_flag("model", "opus");
        launch.set_flag("permission-mode", "plan");
        assert_eq!(
            launch.args,
            ["--effort=low", "--model=opus", "--permission-mode=plan"]
        );
    }
}
