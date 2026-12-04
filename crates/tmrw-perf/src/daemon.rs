//! The T4 criterion "50 concurrent sessions in the daemon": the real `tmrw daemon run` is started
//! on a private set of XDG directories, [`SESSIONS`] background sessions are opened through its
//! socket (`job.spawn`, NDJSON JSON-RPC), and the private memory they add is read from
//! `/proc/<pid>/status`: each worker's `RssAnon`, plus the daemon's own growth.
//!
//! The sessions are idle and the provider points at a closed local port: no request leaves, which is
//! the footprint of a session at rest. Reported against the 10 MiB target, never blocking.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Sessions opened in the daemon.
pub const SESSIONS: usize = 50;

/// The memory the sessions add to the daemon, in KiB of `RssAnon`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DaemonFootprint {
    /// Sessions that were running when measured.
    pub sessions: usize,
    /// The daemon's growth over the sessions.
    pub daemon_kib: f64,
    /// A worker's private memory, median.
    pub worker_kib: f64,
    /// Workers plus daemon growth, over the sessions.
    pub per_session_kib: f64,
}

/// The daemon child, stopped when dropped with the sessions it started: their pty guards
/// outlive a daemon on purpose (a restarted one adopts them), so they are found by the
/// measurement's folder, which every one of them names.
struct Daemon {
    child: Child,
    root: std::path::PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let root = self.root.display().to_string();
        let left: Vec<String> = std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse::<u32>().ok()?;
                let cmdline = std::fs::read(entry.path().join("cmdline")).ok()?;
                (pid != std::process::id() && String::from_utf8_lossy(&cmdline).contains(&root))
                    .then(|| pid.to_string())
            })
            .collect();
        if !left.is_empty() {
            let _ = Command::new("kill").arg("-9").args(&left).status();
        }
    }
}

/// One measurement.
///
/// # Errors
/// When the daemon does not start, refuses a session, or a process cannot be read.
pub fn run(tmrw_bin: &Path) -> Result<DaemonFootprint, String> {
    let root = tempfile::tempdir().map_err(|error| error.to_string())?;
    let env = environment(root.path())?;
    let out = root.path().join("daemon.out");
    let log = std::fs::File::create(&out).map_err(|error| error.to_string())?;
    let child = Command::new(tmrw_bin)
        .args(["daemon", "run"])
        .env_clear()
        .envs(env.iter().map(|(name, value)| (name, value)))
        .current_dir(root.path())
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            log.try_clone().map_err(|error| error.to_string())?,
        ))
        .stderr(Stdio::from(log))
        .spawn()
        .map_err(|error| format!("cannot start {}: {error}", tmrw_bin.display()))?;
    let daemon = Daemon {
        child,
        root: root.path().to_owned(),
    };
    let socket = root.path().join("run/tmrw/daemon.sock");
    let mut rpc = connect(&socket, &out)?;
    rpc.call("hello", json!({ "version": env!("CARGO_PKG_VERSION") }))?;
    settle();
    let before = rss_anon_kib(daemon.child.id())?;
    let mut workers = Vec::new();
    for index in 0..SESSIONS {
        let card = rpc.call(
            "job.spawn",
            json!({
                "id": format!("00000000-0000-4000-8000-{index:012}"),
                "name": format!("perf-{index}"),
                "cwd": root.path(),
                "exe": tmrw_bin,
                "args": [],
                "prompt": null,
                "env": env,
                "resume_from": null,
            }),
        )?;
        workers.push(card["pid"].as_u64().ok_or("job.spawn returned no pid")? as u32);
    }
    settle();
    let mut sizes = workers
        .iter()
        .filter_map(|pid| rss_anon_kib(*pid).ok())
        .collect::<Vec<_>>();
    if sizes.len() < SESSIONS {
        return Err(format!(
            "only {} of {SESSIONS} sessions are still running; see {}",
            sizes.len(),
            out.display()
        ));
    }
    let after = rss_anon_kib(daemon.child.id())?;
    let daemon_kib = (after as f64 - before as f64).max(0.0);
    let total = sizes.iter().sum::<u64>() as f64 + daemon_kib;
    sizes.sort_unstable();
    Ok(DaemonFootprint {
        sessions: SESSIONS,
        daemon_kib,
        worker_kib: sizes[sizes.len() / 2] as f64,
        per_session_kib: total / SESSIONS as f64,
    })
}

/// The environment of the daemon and its workers: nothing of the user's, a provider that nobody
/// listens on.
fn environment(root: &Path) -> Result<Vec<(String, String)>, String> {
    let runtime = root.join("run");
    std::fs::create_dir_all(&runtime).map_err(|error| error.to_string())?;
    std::fs::set_permissions(
        &runtime,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .map_err(|error| error.to_string())?;
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    Ok(Vec::from(
        [
            ("PATH", std::env::var("PATH").unwrap_or_default()),
            ("HOME", at("home")),
            ("XDG_DATA_HOME", at("data")),
            ("XDG_STATE_HOME", at("state")),
            ("XDG_CONFIG_HOME", at("config")),
            ("XDG_RUNTIME_DIR", runtime.to_string_lossy().into_owned()),
            ("TERM", "xterm-256color".into()),
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9".into()),
            ("ANTHROPIC_API_KEY", "perf".into()),
        ]
        .map(|(name, value)| (name.to_owned(), value)),
    ))
}

/// A connection, once the daemon has bound its socket.
fn connect(socket: &Path, log: &Path) -> Result<Rpc, String> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if let Ok(stream) = UnixStream::connect(socket) {
            stream
                .set_read_timeout(Some(Duration::from_secs(30)))
                .map_err(|error| error.to_string())?;
            return Ok(Rpc {
                reader: BufReader::new(stream),
                next: 1,
            });
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!(
        "the daemon does not listen on {} (see {})",
        socket.display(),
        log.display()
    ))
}

fn settle() {
    std::thread::sleep(Duration::from_secs(3));
}

/// A blocking JSON-RPC connection to the daemon.
struct Rpc {
    reader: BufReader<UnixStream>,
    next: u64,
}

impl Rpc {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next;
        self.next += 1;
        let mut line =
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string();
        line.push('\n');
        self.reader
            .get_mut()
            .write_all(line.as_bytes())
            .map_err(|error| error.to_string())?;
        let mut answer = String::new();
        self.reader
            .read_line(&mut answer)
            .map_err(|error| format!("{method}: {error}"))?;
        let mut answer: Value =
            serde_json::from_str(&answer).map_err(|error| format!("{method}: {error}"))?;
        if let Some(error) = answer.get("error") {
            return Err(format!(
                "{method}: {}",
                error["message"].as_str().unwrap_or("refused")
            ));
        }
        Ok(answer["result"].take())
    }
}

/// `RssAnon` of a process, in KiB.
fn rss_anon_kib(pid: u32) -> Result<u64, String> {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .map_err(|error| format!("process {pid}: {error}"))?
        .lines()
        .find_map(|line| line.strip_prefix("RssAnon:"))
        .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
        .ok_or_else(|| format!("process {pid}: no RssAnon"))
}
