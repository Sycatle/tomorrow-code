//! The supervisor: one per user, held by a lock, served on a 0600 socket that only its own uid
//! may use.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use fs4::{FileExt, TryLockError};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{broadcast, watch};

use super::DaemonPaths;
use super::jobs::{Jobs, Launch, Report, short};
use super::log::DaemonLog;
use super::protocol::{
    self, DaemonStatus, INVALID_REQUEST, METHOD_NOT_FOUND, Origin, REFUSED, Request, Response,
    RpcError,
};
use super::routines::Routines;
use super::work::Work;
use super::worktree;

/// Why the supervisor could not start.
#[derive(Debug)]
pub enum StartError {
    /// Another daemon holds the lock: its pid, when the lock file names one.
    Running(Option<u32>),
    Io(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Running(Some(pid)) => write!(
                f,
                "a daemon is already running (pid={pid}). Stop it (`tmrw daemon stop --any`) and \
                 retry."
            ),
            Self::Running(None) => f.write_str(
                "a daemon is already running. Stop it (`tmrw daemon stop --any`) and retry.",
            ),
            Self::Io(message) => f.write_str(message),
        }
    }
}

/// A started supervisor: it holds the lock and listens on the socket until `serve` returns.
#[derive(Debug)]
pub struct Supervisor {
    paths: DaemonPaths,
    // Held for the daemon's life: the lock goes with the file.
    _lock: File,
    listener: UnixListener,
    state: Arc<State>,
}

/// What the connections share.
#[derive(Debug)]
struct State {
    started: Instant,
    origin: Origin,
    uid: u32,
    log: DaemonLog,
    stop: watch::Sender<bool>,
    jobs: Arc<Jobs>,
    work: Arc<Work>,
    routines: Arc<Routines>,
    journal: Option<std::path::PathBuf>,
    connections: AtomicU64,
    /// Whether the workers outlive the daemon, as the `stop` call said.
    keep_workers: std::sync::atomic::AtomicBool,
    /// Whether the daemon stops to start again on a new binary.
    restart: std::sync::atomic::AtomicBool,
}

impl Supervisor {
    /// Takes the single-instance lock, then binds the socket in a 0700 folder, itself 0600.
    pub fn start(paths: DaemonPaths, origin: Origin) -> Result<Self, StartError> {
        let io = |what: &str, error: io::Error| StartError::Io(format!("{what}: {error}"));
        let lock = Self::lock(&paths)?;
        let log = DaemonLog::open(paths.log())
            .map_err(|error| io(&format!("cannot open {}", paths.log().display()), error))?;
        let uid = nix::unistd::getuid().as_raw();
        let dir = paths
            .socket()
            .parent()
            .ok_or_else(|| StartError::Io("the socket path has no folder".to_owned()))?;
        std::fs::create_dir_all(dir)
            .map_err(|error| io(&format!("cannot create {}", dir.display()), error))?;
        let owner = std::fs::metadata(dir)
            .map_err(|error| io(&format!("cannot read {}", dir.display()), error))?
            .uid();
        if owner != uid {
            return Err(StartError::Io(format!(
                "refusing to use daemon dir: {} belongs to uid {owner}, not {uid}",
                dir.display()
            )));
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| io(&format!("cannot restrict {}", dir.display()), error))?;
        // The lock is ours: a socket left there is a dead daemon's.
        let _ = std::fs::remove_file(paths.socket());
        let listener = UnixListener::bind(paths.socket())
            .map_err(|error| io(&format!("cannot bind {}", paths.socket().display()), error))?;
        std::fs::set_permissions(paths.socket(), std::fs::Permissions::from_mode(0o600))
            .map_err(|error| io("cannot restrict the socket", error))?;
        let (stop, _) = watch::channel(false);
        log.line(&format!(
            "[daemon] start pid={} version={} origin={} socket={}",
            std::process::id(),
            protocol::VERSION,
            origin.name(),
            paths.socket().display()
        ));
        let jobs = Jobs::open(paths.jobs());
        if let Some(journal) = &paths.journal
            && let Ok(writer) = tmrw_store::Writer::start(journal)
        {
            let inbox = tmrw_core::Inbox::new(Arc::new(writer));
            let matrix =
                tmrw_core::ParityMatrix::parse(include_str!("../../../../docs/internal/parity.md"));
            let project = std::env::current_dir()
                .map(|dir| dir.to_string_lossy().into_owned())
                .unwrap_or_default();
            let switchover = tmrw_core::Switchover::new(inbox.clone(), project);
            tokio::spawn(async move {
                let _ = switchover.propose(&matrix).await;
            });
            jobs.notify_ends(inbox);
        }
        let paths_journal = paths.journal.clone();
        let work = Arc::new(Work::new(paths.journal.clone(), paths.visits()));
        let routines = Routines::new(paths.journal.clone(), jobs.clone());
        Ok(Self {
            paths,
            _lock: lock,
            listener,
            state: Arc::new(State {
                started: Instant::now(),
                origin,
                uid,
                log,
                stop,
                jobs,
                work,
                routines,
                journal: paths_journal,
                connections: AtomicU64::new(0),
                keep_workers: std::sync::atomic::AtomicBool::new(false),
                restart: std::sync::atomic::AtomicBool::new(false),
            }),
        })
    }

    fn lock(paths: &DaemonPaths) -> Result<File, StartError> {
        let io = |error: io::Error| {
            StartError::Io(format!("cannot open {}: {error}", paths.lock().display()))
        };
        if let Some(dir) = paths.lock().parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(paths.lock())
            .map_err(io)?;
        match FileExt::try_lock(&file) {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let mut pid = String::new();
                let _ = file.read_to_string(&mut pid);
                return Err(StartError::Running(pid.trim().parse().ok()));
            }
            Err(TryLockError::Error(error)) => return Err(io(error)),
        }
        file.set_len(0).map_err(io)?;
        file.rewind().map_err(io)?;
        write!(file, "{}", std::process::id()).map_err(io)?;
        Ok(file)
    }

    /// Hosts the channels of `channels` in the user file: the servers that get the decisions of
    /// the inbox, and the webhooks. Nothing starts without a journal or a declaration.
    fn channels(&self) -> Option<tokio::task::JoinHandle<()>> {
        let journal = self.paths.journal.as_ref()?;
        let dirs = tmrw_config::Dirs::from_env().ok()?;
        let cwd = std::env::current_dir().unwrap_or_default();
        let settings = tmrw_config::Config::load(&cwd, dirs.config())
            .channels()
            .ok()?;
        let state = self.state.clone();
        let log: super::channels::Logger = Arc::new(move |line| state.log.line(line));
        let writer = tmrw_store::Writer::start(journal).ok()?;
        let inbox = tmrw_core::Inbox::new(Arc::new(writer));
        let host = super::channels::ChannelHost::start(settings, inbox, log)?;
        Some(tokio::spawn(host.run()))
    }

    /// Starts the executor of the task graph when the daemon has a journal to keep it in.
    fn executor(
        &self,
        steward: Option<Arc<super::quota::Steward>>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let journal = self.paths.journal.as_ref()?;
        let graph = match tmrw_store::TaskGraph::open(journal) {
            Ok(graph) => graph,
            Err(error) => {
                self.state
                    .log
                    .line(&format!("[daemon] no task graph: {error}"));
                return None;
            }
        };
        let dirs = tmrw_config::Dirs::from_env().ok()?;
        let cwd = std::env::current_dir().unwrap_or_default();
        let configured = tmrw_config::Config::load(&cwd, dirs.config())
            .max_concurrent()
            .ok()
            .flatten();
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let mut warnings = Vec::new();
        let (method, mechanics) =
            crate::session::method_of(&std::env::vars().collect(), &cwd, &mut warnings);
        for warning in warnings {
            self.state.log.line(&format!("[daemon] {warning}"));
        }
        let federation = super::federation::Federation::new(
            crate::remote::Ssh::from_config(&dirs),
            dirs.config().join("remotes.json"),
            journal.with_file_name("remote-nodes.json"),
            dirs.accounts_registry(),
        );
        let config = tmrw_config::Config::load(&cwd, dirs.config());
        let profile = config.guard_profile().unwrap_or("fast").to_owned();
        let models = tmrw_core::RoleModels::new(
            config.executor_model().ok().flatten(),
            config.strong_model().ok().flatten(),
        );
        // `tmrw daemon run` from a project with a source of tickets pilots it: it joins the known projects.
        if super::backlog_of(&cwd).is_some() || super::tickets_source(&cwd).github().is_some() {
            let data = journal.parent().unwrap_or(std::path::Path::new("."));
            if let Err(error) = super::projects::ProjectList::new(data).add(&cwd) {
                self.state
                    .log
                    .line(&format!("[daemon] {} not piloted: {error}", cwd.display()));
            }
        }
        let executor = super::autonomy::Executor::new(
            journal.clone(),
            graph,
            self.state.jobs.clone(),
            self.state.work.sender(),
            tmrw_core::Admission::new(cores, configured),
            tmrw_provider::AccountRegistry::new(dirs.accounts_registry()),
            method,
            mechanics,
            federation,
        )
        .with_profile(&profile)
        .with_models(models)
        .with_quota(steward);
        Some(tokio::spawn(executor.run()))
    }

    /// Starts the updates of the installed service: the check loop, and the confirmation of a
    /// new version once it has served a while.
    fn updater(&self) -> Option<tokio::task::JoinHandle<()>> {
        if self.state.origin != Origin::Service {
            return None;
        }
        let dirs = tmrw_config::Dirs::from_env().ok()?;
        let exe = std::env::current_exe().ok()?;
        let switch = super::updater::Switch::new(dirs.data());
        tokio::spawn(async move {
            tokio::time::sleep(super::updater::CONFIRM_AFTER).await;
            switch.confirm();
        });
        let log = self.state.clone();
        let state = self.state.clone();
        let updater = super::updater::Updater::new(
            self.state.jobs.clone(),
            dirs,
            exe,
            Arc::new(move |line: &str| log.log.line(line)),
            Box::new(move || {
                state.keep_workers.store(true, Ordering::Relaxed);
                state.restart.store(true, Ordering::Relaxed);
                state.stop.send_replace(true);
            }),
        );
        Some(tokio::spawn(updater.run()))
    }

    pub fn paths(&self) -> &DaemonPaths {
        &self.paths
    }

    /// Serves connections until a `stop` call, SIGINT or SIGTERM; then removes the socket. `true`
    /// when it stopped to restart on a new binary.
    pub async fn serve(self) -> bool {
        self.state.jobs.recover();
        self.state.routines.resume();
        let steward = tmrw_config::Dirs::from_env().ok().map(|dirs| {
            Arc::new(super::quota::Steward::open(
                dirs.data().join(super::quota::FILE),
            ))
        });
        let executor = self.executor(steward.clone());
        let channels = self.channels();
        let updater = self.updater();
        let quota = steward
            .zip(tmrw_config::Dirs::from_env().ok())
            .map(|(steward, dirs)| {
                tokio::spawn(super::quota::run(
                    steward,
                    self.state.jobs.clone(),
                    dirs.accounts_registry(),
                ))
            });
        let pr_sets = self
            .paths
            .journal
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(|data| {
                let coordinator =
                    super::pr_set::Coordinator::new(data.to_path_buf(), self.state.jobs.clone());
                tokio::spawn(coordinator.run())
            });
        let log = self.state.clone();
        let web = super::web::start(
            self.state.jobs.clone(),
            self.state.routines.clone(),
            self.state.work.clone(),
            self.paths.journal.clone(),
            move |line| log.log.line(line),
        )
        .await;
        let mut stopped = self.state.stop.subscribe();
        let mut terminate = signal(SignalKind::terminate()).ok();
        let reason = loop {
            tokio::select! {
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        tokio::spawn(Connection::new(stream, self.state.clone()).serve());
                    }
                    Err(error) => self.state.log.line(&format!("[daemon] accept failed: {error}")),
                },
                _ = stopped.changed() => break "shutdown requested via control socket",
                _ = tokio::signal::ctrl_c() => break "SIGINT",
                Some(()) = async {
                    match terminate.as_mut() {
                        Some(terminate) => terminate.recv().await,
                        None => std::future::pending().await,
                    }
                } => break "SIGTERM",
            }
        };
        let _ = std::fs::remove_file(self.paths.socket());
        let keep = self.state.keep_workers.load(Ordering::Relaxed);
        self.state.work.shutdown();
        self.state.routines.shutdown();
        if let Some(executor) = executor {
            executor.abort();
        }
        if let Some(channels) = channels {
            channels.abort();
        }
        if let Some(updater) = updater {
            updater.abort();
        }
        if let Some(pr_sets) = pr_sets {
            pr_sets.abort();
        }
        if let Some(quota) = quota {
            quota.abort();
        }
        for task in web.into_iter().flatten() {
            task.abort();
        }
        self.state.jobs.shutdown(keep).await;
        self.state.log.line(&format!("[daemon] exit: {reason}"));
        self.state.restart.load(Ordering::Relaxed)
    }
}

impl State {
    fn status(&self) -> DaemonStatus {
        DaemonStatus {
            pid: std::process::id(),
            version: protocol::VERSION.to_owned(),
            uptime_secs: self.started.elapsed().as_secs(),
            origin: self.origin,
            log: self.log.path().display().to_string(),
            places: Some(super::web::session_cap()),
        }
    }
}

/// One client on the socket: requests in, responses out, one JSON line each.
struct Connection {
    stream: UnixStream,
    state: Arc<State>,
}

impl Connection {
    fn new(stream: UnixStream, state: Arc<State>) -> Self {
        Self { stream, state }
    }

    async fn serve(self) {
        let Self { stream, state } = self;
        let (read, mut write) = stream.into_split();
        if let Err(refusal) = Self::check_peer(&read, &state) {
            state.log.line(&format!(
                "[daemon] rejecting control connection: {}",
                refusal.message()
            ));
            let _ = Self::send(&mut write, Response::error(Value::Null, refusal)).await;
            return;
        }
        let connection = state.connections.fetch_add(1, Ordering::Relaxed);
        let mut outbox = state.jobs.subscribe(connection);
        let mut lines = BufReader::new(read).lines();
        let mut work: Option<(broadcast::Receiver<String>, Attended)> = None;
        loop {
            let line = tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(line)) => line,
                    _ => break,
                },
                Some(note) = async {
                    match work.as_mut() {
                        Some((events, _)) => loop {
                            match events.recv().await {
                                Ok(note) => break Some(note),
                                Err(broadcast::error::RecvError::Lagged(_)) => {}
                                Err(broadcast::error::RecvError::Closed) => break None,
                            }
                        },
                        None => std::future::pending().await,
                    }
                } => {
                    if Self::send_line(&mut write, note).await.is_err() {
                        break;
                    }
                    continue;
                }
                Some(note) = outbox.recv() => {
                    if Self::send_line(&mut write, note).await.is_err() {
                        break;
                    }
                    continue;
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let request = match serde_json::from_str::<Request>(&line) {
                Ok(request) => request,
                Err(error) => {
                    let response = Response::error(
                        Value::Null,
                        RpcError::new(INVALID_REQUEST, error.to_string()),
                    );
                    if Self::send(&mut write, response).await.is_err() {
                        break;
                    }
                    continue;
                }
            };
            if request.method == protocol::JOB_ATTACH {
                Self::attach(&state, request, write, lines.into_inner()).await;
                state.jobs.disconnect(connection);
                return;
            }
            if request.method == protocol::JOB_NEWS {
                state.jobs.news(request.params);
                continue;
            }
            if request.method == protocol::WORK_WATCH && work.is_none() {
                work = Some((state.work.subscribe(), Attended::new(state.clone())));
            }
            let (response, stop) = Self::answer(&state, connection, request).await;
            let sent = Self::send(&mut write, response).await;
            // The answer goes out before the daemon stops.
            if stop {
                let _ = state.stop.send(true);
            }
            if sent.is_err() {
                break;
            }
        }
        state.jobs.disconnect(connection);
    }

    /// The connection becomes the terminal of a worker: its screen so far, then bytes both ways
    /// until one side goes.
    async fn attach(
        state: &State,
        request: Request,
        mut write: tokio::net::unix::OwnedWriteHalf,
        mut read: BufReader<tokio::net::unix::OwnedReadHalf>,
    ) {
        let params = &request.params;
        let size = (
            params["cols"].as_u64().map_or(120, |n| n.clamp(1, 1000)) as u16,
            params["rows"].as_u64().map_or(40, |n| n.clamp(1, 1000)) as u16,
        );
        let target = params["target"].as_str().unwrap_or_default();
        let attachment = state
            .jobs
            .resolve(target)
            .and_then(|id| state.jobs.attach(&id, size));
        let mut attachment = match attachment {
            Ok(attachment) => attachment,
            Err(error) => {
                let _ = Self::send(&mut write, Response::error(request.id, error)).await;
                return;
            }
        };
        let answer = Response::ok(request.id, json!({ "card": attachment.card.public() }));
        if Self::send(&mut write, answer).await.is_err()
            || write.write_all(&attachment.replay).await.is_err()
            || write
                .write_all(attachment.card.state.osc_7501().as_bytes())
                .await
                .is_err()
        {
            return;
        }
        let mut buf = vec![0u8; 4096];
        loop {
            tokio::select! {
                chunk = attachment.output.recv() => match chunk {
                    Ok(bytes) => {
                        if write.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                },
                typed = read.read(&mut buf) => match typed {
                    Ok(0) | Err(_) => return,
                    Ok(read) => {
                        if let Some((cols, rows)) = Self::resize_frame(&buf[..read]) {
                            let _ = attachment.pty.resize(cols, rows);
                            continue;
                        }
                        if attachment.pty.write_all(&buf[..read]).await.is_err() {
                            return;
                        }
                    }
                },
            }
        }
    }

    /// The size a resize frame of the attached terminal carries, if the bytes are one.
    fn resize_frame(bytes: &[u8]) -> Option<(u16, u16)> {
        let body = bytes
            .strip_prefix(super::attach::RESIZE_PREFIX)?
            .strip_suffix(b"\x07")?;
        let (cols, rows) = std::str::from_utf8(body).ok()?.split_once('x')?;
        Some((
            cols.parse::<u16>().ok()?.clamp(1, 1000),
            rows.parse::<u16>().ok()?.clamp(1, 1000),
        ))
    }

    /// SO_PEERCRED: only the daemon's own uid may drive it.
    fn check_peer(read: &tokio::net::unix::OwnedReadHalf, state: &State) -> Result<(), RpcError> {
        let peer = read.as_ref().peer_cred().map_err(|error| {
            RpcError::refused("EPEERUID", format!("peer uid lookup failed: {error}"))
        })?;
        if peer.uid() != state.uid {
            return Err(RpcError::refused(
                "EPEERUID",
                format!(
                    "permission denied: connecting uid {} != daemon uid {} (retry without sudo, \
                     or as the daemon owner)",
                    peer.uid(),
                    state.uid
                ),
            ));
        }
        Ok(())
    }

    /// The response, and whether the daemon stops once it is sent.
    async fn answer(state: &State, connection: u64, request: Request) -> (Response, bool) {
        let id = request.id.clone();
        let params = &request.params;
        let outcome: Result<Value, RpcError> = match request.method.as_str() {
            protocol::HELLO | protocol::STATUS => Ok(json!(state.status())),
            protocol::STOP => {
                let keep_workers = params["keep_workers"].as_bool().unwrap_or(false);
                state.keep_workers.store(keep_workers, Ordering::Relaxed);
                state.log.line(&format!(
                    "[daemon] stop requested (keep_workers={keep_workers})"
                ));
                return (Response::ok(id, json!({ "pid": std::process::id() })), true);
            }
            protocol::JOB_SPAWN => Self::spawn(state, params),
            protocol::JOB_LIST => Ok(Value::Array(
                state.jobs.list().iter().map(|card| card.public()).collect(),
            )),
            protocol::JOB_LOGS => Self::target(state, params)
                .and_then(|id| state.jobs.logs(&id))
                .map(|text| json!({ "text": text })),
            protocol::JOB_STOP => Self::target(state, params)
                .and_then(|id| state.jobs.stop(&id))
                .map(|card| card.public()),
            protocol::JOB_RM => Self::remove(state, params),
            protocol::JOB_REPLY => Self::reply(state, params).await,
            protocol::JOB_RESPAWN => Self::respawn(state, params).await,
            protocol::JOB_STATE => serde_json::from_value::<Report>(params.clone())
                .map_err(|error| RpcError::new(INVALID_REQUEST, error.to_string()))
                .map(|report| {
                    state.jobs.publish(connection, report);
                    json!({})
                }),
            protocol::JOB_BEAT => {
                state.jobs.beat(params["id"].as_str().unwrap_or_default());
                Ok(json!({}))
            }
            protocol::BATCH_START => super::batch::start(state.journal.as_deref(), params).await,
            protocol::INTENT_LAUNCH => super::intent::launch(state.journal.as_deref(), params),
            protocol::ROUTINE => state
                .routines
                .manage(params)
                .map_err(|message| RpcError::new(REFUSED, message)),
            protocol::WORK_WATCH => Self::watch(state, params),
            protocol::TICKET_REPOS => state
                .journal
                .as_deref()
                .and_then(std::path::Path::parent)
                .ok_or_else(|| "the daemon has no data folder".to_owned())
                .and_then(|data| super::pr_set::choose_for(data, &state.work, params))
                .map_err(|message| RpcError::new(REFUSED, message)),
            protocol::PILOT_SWITCH | protocol::PILOT_NEXT => state
                .journal
                .as_deref()
                .and_then(std::path::Path::parent)
                .ok_or_else(|| "the daemon has no data folder".to_owned())
                .and_then(|data| super::autopilot::drive(data, &request.method, params))
                .map_err(|message| RpcError::new(REFUSED, message)),
            protocol::TRIGGER_FIRE => Self::fire(state, params),
            protocol::WORK_SYNC => {
                state
                    .work
                    .sync(params["root"].as_str().map(std::path::Path::new));
                Ok(json!({}))
            }
            protocol::WORK_VISIT => params["client"]
                .as_str()
                .map(|client| {
                    let previous = state.work.visit(client);
                    let digest = previous.map(|since| state.work.digest(since));
                    json!({ "previous": previous, "digest": digest })
                })
                .ok_or_else(|| RpcError::new(INVALID_REQUEST, "work.visit needs a client")),
            protocol::TELEPORT_CODE_EXPORT => super::teleport::code_export(params).await,
            protocol::TELEPORT_CODE_IMPORT => {
                super::teleport::code_import(state.journal.as_deref(), params).await
            }
            protocol::SESSION_ROUTE
            | protocol::SESSION_PLACE
            | protocol::SESSION_DIFF
            | protocol::SESSION_RETURN => Self::routing(state, &request.method, params).await,
            protocol::ACCOUNT_DELEGATED => match tmrw_config::Dirs::from_env() {
                Ok(dirs) => super::accounts::delegated(&dirs.accounts_registry(), params),
                Err(error) => Err(RpcError::new(protocol::REFUSED, error.to_string())),
            },
            protocol::ACCOUNT_DELEGATE => match tmrw_config::Dirs::from_env() {
                Ok(dirs) => super::accounts::receive(&dirs.accounts_registry(), params).await,
                Err(error) => Err(RpcError::new(protocol::REFUSED, error.to_string())),
            },
            protocol::TELEPORT_EXPORT => {
                super::teleport::export(state.journal.as_deref(), params).await
            }
            protocol::TELEPORT_IMPORT => {
                super::teleport::import(state.journal.as_deref(), params).await
            }
            protocol::TELEPORT_FREEZE => super::teleport::freeze(state.journal.as_deref(), params),
            method => Err(RpcError::new(
                METHOD_NOT_FOUND,
                format!("unknown method: {method}"),
            )),
        };
        let response = match outcome {
            Ok(result) => Response::ok(id, result),
            Err(error) => Response::error(id, error),
        };
        (response, false)
    }

    /// A local POST for a webhook trigger: `root`, `id`, `token`, and an optional `payload`.
    fn fire(state: &State, params: &Value) -> Result<Value, RpcError> {
        let text = |key: &str| params[key].as_str();
        let (Some(root), Some(id), Some(token)) = (text("root"), text("id"), text("token")) else {
            return Err(RpcError::new(
                INVALID_REQUEST,
                "trigger.fire needs a root, an id and a token",
            ));
        };
        state
            .routines
            .webhook(
                std::path::Path::new(root),
                id,
                token,
                text("payload"),
                params["api"] == true,
            )
            .map_err(|message| RpcError::new(REFUSED, message))?;
        Ok(json!({}))
    }

    fn watch(state: &State, params: &Value) -> Result<Value, RpcError> {
        let root = params["root"]
            .as_str()
            .ok_or_else(|| RpcError::new(INVALID_REQUEST, "work.watch needs a root"))?;
        let github = params["github"].as_str().map(str::to_owned);
        state.routines.watch(root.into());
        state
            .work
            .watch(root.into(), github)
            .map_err(|message| RpcError::new(REFUSED, message))?;
        Ok(json!({}))
    }

    fn target(state: &State, params: &Value) -> Result<String, RpcError> {
        state
            .jobs
            .resolve(params["target"].as_str().unwrap_or_default())
    }

    fn spawn(state: &State, params: &Value) -> Result<Value, RpcError> {
        let mut launch: Launch = serde_json::from_value(params.clone())
            .map_err(|error| RpcError::new(INVALID_REQUEST, error.to_string()))?;
        // A placement from another host does not know this machine's binary or environment.
        if launch.exe.as_os_str().is_empty() {
            launch.exe = std::env::current_exe().unwrap_or_default();
            launch.env = std::env::vars().collect();
        }
        let card = state.jobs.spawn(launch)?;
        state.log.line(&format!(
            "[daemon] session {} started pid={}",
            short(&card.id),
            card.pid.unwrap_or_default()
        ));
        Ok(card.public())
    }

    /// `session.route`: where a session of `params.cwd` would start (`params.host` when chosen),
    /// among the places of this machine and of the hosts; `session.place`: starts
    /// `params.launch` on `params.host`, in the copy of its project there.
    async fn routing(state: &State, method: &str, params: &Value) -> Result<Value, RpcError> {
        let refused = |message: String| RpcError::new(protocol::REFUSED, message);
        let dirs = tmrw_config::Dirs::from_env().map_err(|error| refused(error.to_string()))?;
        let data = state
            .journal
            .as_deref()
            .and_then(std::path::Path::parent)
            .ok_or_else(|| refused("this daemon keeps no registry".to_owned()))?;
        let registry = crate::projects::RegistryFile::of_machine(data);
        let hosts = super::routing::SshHosts::of(&dirs);
        let dispatch = super::routing::Dispatch::new(&registry, &hosts);
        let host = params["host"].as_str().filter(|host| !host.is_empty());
        let field = |name: &str| params[name].as_str().unwrap_or_default().to_owned();
        match (method, host) {
            (protocol::SESSION_DIFF, Some(host)) => {
                return dispatch.diff(host, &field("id")).await.map_err(refused);
            }
            (protocol::SESSION_DIFF, None) => {
                let id = Self::target(state, params)?;
                let card = state.jobs.list().into_iter().find(|card| card.id == id);
                let cwd = card.ok_or_else(|| refused(format!("no session {id}")))?.cwd;
                let mut checkout = super::routing::checkout_of(&cwd).await.map_err(refused)?;
                checkout["id"] = json!(id);
                return Ok(checkout);
            }
            (protocol::SESSION_RETURN, Some(host)) => {
                let cwd = std::path::PathBuf::from(field("cwd"));
                return dispatch
                    .bring_back(host, &cwd, &field("branch"))
                    .await
                    .map(|()| Value::Null)
                    .map_err(refused);
            }
            (protocol::SESSION_RETURN, None) => {
                return dispatch
                    .give_back_now(&field("id"))
                    .await
                    .map(|()| Value::Null)
                    .map_err(refused);
            }
            _ => {}
        }
        if method == protocol::SESSION_PLACE {
            let launch: Launch = serde_json::from_value(params["launch"].clone())
                .map_err(|error| RpcError::new(INVALID_REQUEST, error.to_string()))?;
            let host = host.ok_or_else(|| refused("no host to start on".to_owned()))?;
            return dispatch.place(host, launch).await.map_err(refused);
        }
        let running = state
            .jobs
            .list()
            .iter()
            .filter(|card| card.state != super::jobs::JobState::Exited)
            .count();
        let free = super::web::session_cap().saturating_sub(running);
        let cwd = std::path::Path::new(params["cwd"].as_str().unwrap_or_default());
        dispatch
            .route(cwd, host, free)
            .await
            .map(|routed| routed.to_json())
            .map_err(refused)
    }

    /// Types a prompt into a session and sends it, without anyone attached.
    async fn reply(state: &State, params: &Value) -> Result<Value, RpcError> {
        let id = Self::target(state, params)?;
        let text = params["text"].as_str().unwrap_or_default();
        state.jobs.reply(&id, text).await?;
        Ok(json!({ "id": id }))
    }

    fn remove(state: &State, params: &Value) -> Result<Value, RpcError> {
        let id = Self::target(state, params)?;
        let card = state
            .jobs
            .list()
            .into_iter()
            .find(|card| card.id == id)
            .ok_or_else(|| RpcError::new(REFUSED, "no such session"))?;
        let discard = params["discard_unpushed"].as_bool().unwrap_or(false);
        let force = params["force_remove_worktree"].as_bool().unwrap_or(false);
        let tree = worktree::check(&card.cwd, discard, force)
            .map_err(|message| RpcError::new(REFUSED, message))?;
        let card = state.jobs.remove(&id)?;
        let removed = match tree {
            Some(path) => {
                worktree::remove(&path).map_err(|message| RpcError::new(REFUSED, message))?;
                Some(path.display().to_string())
            }
            None => None,
        };
        state
            .log
            .line(&format!("[daemon] session {} removed", short(&card.id)));
        Ok(json!({ "id": card.id, "worktree": removed }))
    }

    async fn respawn(state: &State, params: &Value) -> Result<Value, RpcError> {
        let exe = params["exe"]
            .as_str()
            .map_or_else(|| std::env::current_exe().unwrap_or_default(), Into::into);
        let ids = if params["target"].is_null() {
            let ids = state.jobs.running(None);
            if ids.is_empty() {
                return Err(RpcError::new(REFUSED, "no running sessions to restart"));
            }
            ids
        } else {
            vec![Self::target(state, params)?]
        };
        let mut cards = Vec::new();
        for id in ids {
            cards.push(state.jobs.respawn(&id, exe.clone()).await?.public());
        }
        Ok(Value::Array(cards))
    }

    async fn send(
        write: &mut tokio::net::unix::OwnedWriteHalf,
        response: Response,
    ) -> io::Result<()> {
        let line = serde_json::to_string(&response).map_err(io::Error::other)?;
        Self::send_line(write, line).await
    }

    async fn send_line(
        write: &mut tokio::net::unix::OwnedWriteHalf,
        mut line: String,
    ) -> io::Result<()> {
        line.push('\n');
        write.write_all(line.as_bytes()).await?;
        write.flush().await
    }
}

/// A client that watches the work: the sources are read faster while it is there.
struct Attended(Arc<State>);

impl Attended {
    fn new(state: Arc<State>) -> Self {
        state.work.attach();
        Self(state)
    }
}

impl Drop for Attended {
    fn drop(&mut self) {
        self.0.work.detach();
    }
}
