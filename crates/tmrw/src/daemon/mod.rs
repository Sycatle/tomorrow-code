//! `tmrw daemon`: the supervisor of background sessions (ADR 0002). It runs once per user, held
//! by a lock, and is driven by JSON-RPC on a 0600 Unix socket that only its uid may use.

mod client;
mod log;
pub(crate) mod protocol;
mod server;

use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Args, Subcommand};

pub use client::{CallError, Client};
pub use protocol::{DaemonStatus, Origin, RpcError, VERSION, format_uptime};
pub use server::{StartError, Supervisor};

/// How long `daemon stop` waits for the daemon to go.
const STOP_WAIT: Duration = Duration::from_secs(10);

#[derive(Debug, Args)]
pub struct DaemonArgs {
    #[command(subcommand)]
    command: Option<DaemonCommand>,
    /// Log file (default: $XDG_STATE_HOME/tmrw/daemon.log)
    #[arg(long, global = true, value_name = "PATH")]
    log_file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Run the supervisor in the foreground (default when piped)
    Run {
        /// Who started it: the service unit and on-demand clients say so
        #[arg(long, value_enum, default_value = "foreground", hide = true)]
        origin: Origin,
    },
    /// Show daemon pid, version, uptime
    Status,
    /// Tail the daemon log (Ctrl-C to stop)
    Logs,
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
}

impl DaemonPaths {
    pub fn new(socket: PathBuf, lock: PathBuf, log: PathBuf) -> Self {
        Self { socket, lock, log }
    }

    /// The paths of the XDG folders; `log` replaces the default log file.
    pub fn from_dirs(dirs: &tmrw_config::Dirs, log: Option<PathBuf>) -> Self {
        Self {
            socket: dirs.daemon_socket(),
            lock: dirs.daemon_lock(),
            log: log.unwrap_or_else(|| dirs.daemon_log()),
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
}

/// Runs a `tmrw daemon` command; returns the exit code.
pub async fn run(
    args: DaemonArgs,
    dirs: &tmrw_config::Dirs,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let paths = DaemonPaths::from_dirs(dirs, args.log_file);
    let command = match args.command {
        Some(command) => command,
        None if !io::stdin().is_terminal() => DaemonCommand::Run {
            origin: Origin::Foreground,
        },
        None => {
            let _ = writeln!(
                err,
                "Usage: tmrw daemon <run|status|logs|stop> [options]. See `tmrw daemon --help`."
            );
            return 1;
        }
    };
    match command {
        DaemonCommand::Run { origin } => run_supervisor(paths, origin, err).await,
        DaemonCommand::Status => status(&paths, out, err).await,
        DaemonCommand::Logs => match log::follow(paths.log(), out, err) {
            Ok(()) => 0,
            Err(error) => {
                let _ = writeln!(err, "cannot read {}: {error}", paths.log().display());
                1
            }
        },
        DaemonCommand::Stop { any, keep_workers } => {
            stop(&paths, any, keep_workers, out, err).await
        }
    }
}

async fn run_supervisor(paths: DaemonPaths, origin: Origin, err: &mut impl Write) -> i32 {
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
    supervisor.serve().await;
    0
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
