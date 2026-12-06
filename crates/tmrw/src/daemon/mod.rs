//! `tmrw daemon`: the supervisor of background sessions (ADR 0002). It runs once per user, held
//! by a lock, and is driven by JSON-RPC on a 0600 Unix socket that only its uid may use.

mod accounts;
mod agents_view;
pub mod attach;
mod autonomy;
mod autopilot;
pub mod batch;
mod capacity;
mod channels;
mod client;
mod consignes;
pub mod control;
mod extensions;
mod federation;
pub mod guard;
pub(crate) mod intent;
pub mod jobs;
mod journal_page;
mod log;
mod objectives;
mod pilot;
mod plan_b;
mod planning;
mod pr_set;
mod projects;
pub(crate) mod protocol;
mod prs;
mod pty;
mod queue;
pub(crate) mod quota;
mod review;
mod routines;
mod routing;
mod server;
mod service;
pub mod sessions;
mod settings_page;
pub(crate) mod system;
pub mod teleport;
pub mod terminals;
mod triggers;
mod updater;
mod web;
mod work;
mod worktree;

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};

pub use client::{CallError, Client};
pub use protocol::{DaemonStatus, Origin, RpcError, VERSION, format_uptime};
pub use server::{StartError, Supervisor};
pub use service::{Service, ServiceOffer, ensure, health};
pub use updater::Status as UpdateStatus;

/// How long `daemon stop` waits for the daemon to go.
const STOP_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Args)]
pub struct DaemonArgs {
    #[command(subcommand)]
    command: Option<DaemonCommand>,
    /// Log file (default: $XDG_STATE_HOME/tmrw/daemon.log)
    #[arg(long, global = true, value_name = "PATH")]
    log_file: Option<PathBuf>,
    /// Show a six-digit code to type in the System page of the web, to join that daemon's fleet
    #[arg(long)]
    join: bool,
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Run the supervisor in the foreground (default when piped)
    Run {
        /// Who started it: the service unit and on-demand clients say so
        #[arg(long, value_enum, default_value = "foreground", hide = true)]
        origin: Origin,
    },
    /// Bridge stdin and stdout to the daemon's socket (what `ssh <host> tmrw daemon connect` runs)
    Connect,
    /// Install and start the systemd user service
    Install,
    /// Stop and remove the systemd user service
    Uninstall,
    /// Start the installed service
    Start,
    /// Restart the installed service
    Restart,
    /// Show daemon pid, version, uptime
    Status,
    /// Tail the daemon log (Ctrl-C to stop)
    Logs,
    /// Whether this machine waits with that code of `--join` (spends it); asked over SSH
    #[command(hide = true)]
    JoinCheck { code: String },
    /// Shut down the supervisor and terminate background sessions
    Stop {
        /// Also stop a transient (non-service) daemon
        #[arg(long)]
        any: bool,
        /// Leave detached sessions running
        #[arg(long)]
        keep_workers: bool,
    },
}

/// Where the daemon keeps its socket, lock and log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonPaths {
    socket: PathBuf,
    lock: PathBuf,
    log: PathBuf,
    journal: Option<PathBuf>,
    remote: Option<(String, crate::remote::Ssh)>,
}

impl DaemonPaths {
    pub fn new(socket: PathBuf, lock: PathBuf, log: PathBuf) -> Self {
        Self {
            socket,
            lock,
            log,
            journal: None,
            remote: None,
        }
    }

    /// The paths of the XDG folders; `log` replaces the default log file.
    pub fn from_dirs(dirs: &tmrw_config::Dirs, log: Option<PathBuf>) -> Self {
        Self {
            socket: dirs.daemon_socket(),
            lock: dirs.daemon_lock(),
            log: log.unwrap_or_else(|| dirs.daemon_log()),
            journal: Some(dirs.journal()),
            remote: None,
        }
    }

    /// The journal the work is recorded in.
    pub fn with_journal(mut self, journal: PathBuf) -> Self {
        self.journal = Some(journal);
        self
    }

    /// The paths of the daemon of `host` when there is one: every connection then goes over the
    /// SSH bridge, and the local socket is not used.
    pub fn over(mut self, dirs: &tmrw_config::Dirs, host: Option<&str>) -> Self {
        self.remote = host.map(|host| (host.to_owned(), crate::remote::Ssh::from_config(dirs)));
        self
    }

    /// The host of the daemon these paths reach, `None` for this machine.
    pub fn host(&self) -> Option<&str> {
        self.remote.as_ref().map(|(host, _)| host.as_str())
    }

    /// Connects to the daemon, here or on the remote host; an unreachable host is an error at once.
    pub async fn connect(&self) -> Result<Client, CallError> {
        let Some((host, ssh)) = &self.remote else {
            return Client::connect(&self.socket).await;
        };
        let mut client = ssh.client(host)?;
        match tokio::time::timeout(Duration::from_secs(15), client.status()).await {
            Ok(Ok(_)) => Ok(client),
            Ok(Err(error)) => Err(CallError::Io(std::io::Error::other(format!(
                "cannot reach the daemon of {host} ({error}): is tmrw installed there? `tmrw remote add {host}`"
            )))),
            Err(_) => Err(CallError::Io(std::io::Error::other(format!(
                "{host} did not answer within 15 s"
            )))),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn lock(&self) -> &Path {
        &self.lock
    }

    pub fn log(&self) -> &Path {
        &self.log
    }

    /// The last visit of each client, written by the daemon alone: beside the lock.
    pub(crate) fn visits(&self) -> PathBuf {
        self.lock.parent().map_or_else(
            || PathBuf::from("visits.json"),
            |dir| dir.join("visits.json"),
        )
    }

    /// The cards of the background sessions, written by the daemon alone: beside the lock.
    pub fn jobs(&self) -> PathBuf {
        self.lock
            .parent()
            .map_or_else(|| PathBuf::from("jobs"), |dir| dir.join("jobs"))
    }
}

/// Runs the supervisor in the foreground, which serves the web API on 127.0.0.1; what
/// `tmrw serve --http` is.
pub async fn serve_http(dirs: &tmrw_config::Dirs, err: &mut impl Write) -> i32 {
    run_supervisor(DaemonPaths::from_dirs(dirs, None), Origin::Foreground, err).await
}

/// Runs a `tmrw daemon` command; returns the exit code.
pub async fn run(
    args: DaemonArgs,
    dirs: &tmrw_config::Dirs,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    if args.join {
        return match crate::join::JoinCode::new(dirs.state()).issue() {
            Ok(code) => {
                let _ = writeln!(
                    out,
                    "Code: {code}\nEnter it in System > Add a machine within 5 minutes.\nThe daemon that receives it must reach this machine over SSH (a `Host` of its ~/.ssh/config)."
                );
                0
            }
            Err(error) => {
                let _ = writeln!(err, "cannot keep the code: {error}");
                1
            }
        };
    }
    let paths = DaemonPaths::from_dirs(dirs, args.log_file);
    let command = match args.command {
        Some(command) => command,
        None if !io::stdin().is_terminal() => DaemonCommand::Run {
            origin: Origin::Foreground,
        },
        None => {
            let _ = writeln!(
                err,
                "Usage: tmrw daemon <run|install|uninstall|start|restart|status|logs|stop> [options], or `tmrw daemon --join`. See `tmrw daemon --help`."
            );
            return 1;
        }
    };
    match command {
        DaemonCommand::Run { origin } => run_supervisor(paths, origin, err).await,
        DaemonCommand::Connect => connect_bridge(&paths, err).await,
        DaemonCommand::Install => {
            if let Err(error) = service::hand_over(&paths, STOP_WAIT, out).await {
                let _ = writeln!(err, "{error}");
                return 1;
            }
            service_call(dirs, out, err, |service, out| {
                let port = crate::web_pair::port(&std::env::current_dir().unwrap_or_default());
                service.install(paths.log(), port, out)
            })
        }
        DaemonCommand::Uninstall => {
            service_call(dirs, out, err, |service, out| service.uninstall(out))
        }
        DaemonCommand::Start => service_call(dirs, out, err, |service, _| service.start()),
        DaemonCommand::Restart => service_call(dirs, out, err, |service, _| service.restart()),
        DaemonCommand::Status => status(&paths, out, err).await,
        DaemonCommand::Logs => match log::follow(paths.log(), out, err) {
            Ok(()) => 0,
            Err(error) => {
                let _ = writeln!(err, "cannot read {}: {error}", paths.log().display());
                1
            }
        },
        DaemonCommand::JoinCheck { code } => {
            i32::from(!crate::join::JoinCode::new(dirs.state()).redeem(&code))
        }
        DaemonCommand::Stop { any, keep_workers } => {
            stop(&paths, any, keep_workers, out, err).await
        }
    }
}

/// Copies stdin to the socket and the socket to stdout until either side closes. The socket
/// is the daemon's own, 0600, so the uid of the SSH login is the whole authentication.
async fn connect_bridge(paths: &DaemonPaths, err: &mut impl Write) -> i32 {
    let stream = match tokio::net::UnixStream::connect(paths.socket()).await {
        Ok(stream) => stream,
        Err(error) => {
            let _ = writeln!(err, "no daemon at {}: {error}", paths.socket().display());
            return 1;
        }
    };
    let (mut read, mut write) = stream.into_split();
    let mut stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    tokio::select! {
        _ = tokio::io::copy(&mut stdin, &mut write) => {}
        _ = tokio::io::copy(&mut read, &mut stdout) => {}
    }
    let _ = tokio::io::AsyncWriteExt::flush(&mut stdout).await;
    0
}

/// The source of tickets the `tickets.source` setting of the project at `root` names.
pub(crate) fn tickets_source(root: &Path) -> tmrw_work::SourceSetting {
    let setting = tmrw_config::Dirs::from_env().ok().and_then(|dirs| {
        tmrw_config::Config::load(root, dirs.config())
            .tickets_source()
            .ok()
            .flatten()
            .map(str::to_owned)
    });
    tmrw_work::SourceSetting::parse(setting.as_deref())
}

/// The backlog file of the project at `root`, where `tickets.source` puts it.
pub(crate) fn backlog_of(root: &Path) -> Option<tmrw_work::BacklogFile> {
    tmrw_work::BacklogFile::locate(root, tickets_source(root).backlog())
}

async fn run_supervisor(paths: DaemonPaths, origin: Origin, err: &mut impl Write) -> i32 {
    if origin == Origin::Service
        && let Ok(dirs) = tmrw_config::Dirs::from_env()
        && updater::Switch::new(dirs.data()).on_start(&mut |line| {
            let _ = writeln!(err, "{line}");
        })
    {
        return updater::RESTART;
    }
    let supervisor = match Supervisor::start(paths, origin) {
        Ok(supervisor) => supervisor,
        Err(error) => {
            let _ = writeln!(err, "{error}");
            return 1;
        }
    };
    let _ = writeln!(
        err,
        "daemon running: pid={} socket={} log={}",
        std::process::id(),
        supervisor.paths().socket().display(),
        supervisor.paths().log().display()
    );
    let restart = supervisor.serve().await;
    if origin == Origin::Transient {
        let _ = writeln!(err, "{}", service::TRANSIENT_STOP);
    }
    if restart { updater::RESTART } else { 0 }
}

async fn status(paths: &DaemonPaths, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let status = match connect(paths).await {
        Ok(mut client) => client.status().await,
        Err(error) => Err(error),
    };
    match status {
        Ok(status) => {
            let _ = writeln!(
                out,
                "pid:     {}\nversion: {}\nuptime:  {}\norigin:  {}\nlog:     {}",
                status.pid,
                status.version,
                format_uptime(status.uptime_secs),
                status.origin.name(),
                status.log
            );
            if let Err(warning) = status.check_version() {
                let _ = writeln!(err, "warning: {warning}");
            }
            0
        }
        Err(CallError::NotRunning) => {
            let _ = writeln!(out, "not running");
            1
        }
        Err(error) => {
            let _ = writeln!(err, "{error}");
            1
        }
    }
}

async fn stop(
    paths: &DaemonPaths,
    any: bool,
    keep_workers: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let result = async {
        let mut client = connect(paths).await?;
        let status = client.status().await?;
        if status.origin != Origin::Service && !any {
            return Ok(Err(status));
        }
        client.stop(keep_workers, STOP_WAIT).await?;
        Ok(Ok(status))
    }
    .await;
    match result {
        Ok(Ok(status)) => {
            let _ = writeln!(out, "stopped the daemon (pid={})", status.pid);
            0
        }
        Ok(Err(status)) => {
            let _ = writeln!(
                err,
                "no background service is installed, but a daemon is running (pid={}, origin={}). \
                 Run `tmrw daemon stop --any` to stop it.",
                status.pid,
                status.origin.name()
            );
            1
        }
        Err(CallError::NotRunning) => {
            let _ = writeln!(out, "no daemon running");
            0
        }
        Err(error) => {
            let _ = writeln!(err, "stop failed: {error}");
            1
        }
    }
}

async fn connect(paths: &DaemonPaths) -> Result<Client, CallError> {
    Client::connect(paths.socket()).await
}

fn service_call(
    dirs: &tmrw_config::Dirs,
    out: &mut impl Write,
    err: &mut impl Write,
    call: impl FnOnce(&Service, &mut dyn Write) -> Result<(), String>,
) -> i32 {
    match call(&Service::new(dirs), out) {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(err, "{error}");
            1
        }
    }
}

/// What `tmrw uninstall` takes away before the binary: the background service, which would go on
/// starting it, and the copy the updater keeps beside it (`~/.local/bin/tmrw.previous`). Returns
/// the exit code.
pub fn uninstall_leftovers(
    dirs: &tmrw_config::Dirs,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let service = Service::new(dirs);
    if service.installed()
        && let Err(error) = service.uninstall(out)
    {
        let _ = writeln!(err, "{error}: run 'tmrw daemon uninstall' first");
        return 1;
    }
    let Some(home) = std::env::var_os("HOME") else {
        return 0;
    };
    let previous = PathBuf::from(home).join(".local/bin/tmrw.previous");
    match std::fs::remove_file(&previous) {
        Ok(()) => {
            let _ = writeln!(out, "removed {}", previous.display());
            0
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => {
            let _ = writeln!(err, "Error: {}: {error}", previous.display());
            1
        }
    }
}
