//! The supervisor: one per user, held by a lock, served on a 0600 socket that only its own uid
//! may use.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::Arc;
use std::time::Instant;

use fs4::{FileExt, TryLockError};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

use super::DaemonPaths;
use super::log::DaemonLog;
use super::protocol::{
    self, DaemonStatus, INVALID_REQUEST, METHOD_NOT_FOUND, Origin, Request, Response, RpcError,
};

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

    pub fn paths(&self) -> &DaemonPaths {
        &self.paths
    }

    /// Serves connections until a `stop` call, SIGINT or SIGTERM; then removes the socket.
    pub async fn serve(self) {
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
        self.state.log.line(&format!("[daemon] exit: {reason}"));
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
        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim().is_empty() {
                continue;
            }
            let (response, stop) = match serde_json::from_str::<Request>(&line) {
                Ok(request) => Self::answer(&state, request),
                Err(error) => (
                    Response::error(
                        Value::Null,
                        RpcError::new(INVALID_REQUEST, error.to_string()),
                    ),
                    false,
                ),
            };
            let sent = Self::send(&mut write, response).await;
            // The answer goes out before the daemon stops.
            if stop {
                let _ = state.stop.send(true);
            }
            if sent.is_err() {
                return;
            }
        }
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
    fn answer(state: &State, request: Request) -> (Response, bool) {
        match request.method.as_str() {
            protocol::HELLO | protocol::STATUS => {
                (Response::ok(request.id, json!(state.status())), false)
            }
            protocol::STOP => {
                let keep_workers = request.params["keep_workers"].as_bool().unwrap_or(false);
                state.log.line(&format!(
                    "[daemon] stop requested (keep_workers={keep_workers})"
                ));
                (
                    Response::ok(request.id, json!({ "pid": std::process::id() })),
                    true,
                )
            }
            method => (
                Response::error(
                    request.id,
                    RpcError::new(METHOD_NOT_FOUND, format!("unknown method: {method}")),
                ),
                false,
            ),
        }
    }

    async fn send(
        write: &mut tokio::net::unix::OwnedWriteHalf,
        response: Response,
    ) -> io::Result<()> {
        let mut line = serde_json::to_vec(&response).map_err(io::Error::other)?;
        line.push(b'\n');
        write.write_all(&line).await?;
        write.flush().await
    }
}
