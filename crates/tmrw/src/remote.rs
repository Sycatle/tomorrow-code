//! `tmrw remote add|list|rm`: the hosts whose daemon this one reaches over SSH (ADR 0002, D5 and
//! D6). The transport is `ssh <host> tmrw daemon connect`, a stdio bridge to the socket of the
//! remote daemon: SSH and the uid are the whole authentication, no token and no TCP port.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use tmrw_config::{Config, Dirs};
use tokio::process::Command;

use crate::daemon::{CallError, Client};

/// Where the binary lands on a host, relative to its home (ssh starts there).
pub(crate) const REMOTE_BIN: &str = ".local/bin/tmrw";
/// The extensions of `~/.claude` that follow `remote add`; never a settings or secrets file.
const EXTENSIONS: [&str; 6] = [
    "CLAUDE.md",
    "rules",
    "skills",
    "agents",
    "commands",
    "output-styles",
];
/// How long `remote list` waits for one host.
const PROBE: Duration = Duration::from_secs(10);

#[derive(Debug, Args)]
pub struct RemoteArgs {
    #[command(subcommand)]
    command: RemoteCommand,
}

#[derive(Debug, Subcommand)]
enum RemoteCommand {
    /// Install tmrw on a host over SSH, sign it in, and remember it
    Add {
        /// The host as `ssh` names it (`user@host`, or an alias of ~/.ssh/config)
        host: String,
    },
    /// Refresh the extensions of ~/.claude copied to a host
    Sync { host: String },
    /// List the hosts, whether their daemon answers, its version and the load
    List,
    /// Forget a host (nothing is removed from it)
    Rm { host: String },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Remotes {
    hosts: Vec<String>,
}

/// The hosts `remotes.json` lists.
pub(crate) fn hosts(file: &Path) -> Vec<String> {
    RemoteStore(file.to_path_buf()).load().hosts
}

/// Takes `host` out of `remotes.json`; whether it was there.
pub(crate) fn forget(file: &Path, host: &str) -> std::io::Result<bool> {
    let store = RemoteStore(file.to_path_buf());
    let mut remotes = store.load();
    let before = remotes.hosts.len();
    remotes.hosts.retain(|known| known != host);
    if remotes.hosts.len() == before {
        return Ok(false);
    }
    store.save(&remotes).map(|()| true)
}

/// The file of the hosts, `remotes.json` of the config folder.
struct RemoteStore(PathBuf);

impl RemoteStore {
    fn load(&self) -> Remotes {
        std::fs::read_to_string(&self.0)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self, remotes: &Remotes) -> std::io::Result<()> {
        if let Some(folder) = self.0.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let text = serde_json::to_string_pretty(remotes).map_err(std::io::Error::other)?;
        std::fs::write(&self.0, text + "\n")
    }
}

/// The `ssh` that carries every remote call: `remote.ssh_command` of the user file, else `ssh`
/// with a ControlMaster of tmrw's own that the calls share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ssh {
    program: String,
    args: Vec<String>,
}

impl Ssh {
    pub fn from_config(dirs: &Dirs) -> Self {
        let config = Config::load(Path::new("."), dirs.config());
        if let Ok(Some(line)) = config.ssh_command() {
            let mut words = line.split_whitespace().map(str::to_owned);
            if let Some(program) = words.next() {
                return Self {
                    program,
                    args: words.collect(),
                };
            }
        }
        let control = dirs.runtime().join("ssh-%C");
        Self {
            program: "ssh".into(),
            args: [
                "-o".into(),
                "ConnectTimeout=10".into(),
                "-o".into(),
                "ControlMaster=auto".into(),
                "-o".into(),
                "ControlPersist=120".into(),
                "-o".into(),
                format!("ControlPath={}", control.display()),
            ]
            .into(),
        }
    }

    fn command(&self, host: &str, remote: &[&str]) -> Command {
        self.command_with(&[], host, remote)
    }

    fn command_with(&self, options: &[&str], host: &str, remote: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .args(options)
            .arg(host)
            .args(remote);
        command.kill_on_drop(true);
        command
    }

    /// The client of the daemon of `host`, over the bridge.
    pub fn client(&self, host: &str) -> Result<Client, CallError> {
        let mut command = self.command(host, &[REMOTE_BIN, "daemon", "connect"]);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Client::bridged(command.spawn()?)
    }

    /// The output of a remote command, trimmed; `None` when it fails.
    pub(crate) async fn output(&self, host: &str, remote: &[&str]) -> Option<String> {
        let output = self
            .command(host, remote)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .await
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    /// The raw output of a remote command; `None` when it fails.
    pub(crate) async fn bytes(&self, host: &str, remote: &[&str]) -> Option<Vec<u8>> {
        let output = self
            .command(host, remote)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .await
            .ok()?;
        output.status.success().then_some(output.stdout)
    }

    /// Runs a remote command with this terminal (`-t` for a login).
    async fn interactive(&self, host: &str, remote: &[&str]) -> bool {
        let mut command = self.command_with(&["-t"], host, remote);
        command.status().await.is_ok_and(|status| status.success())
    }
}

impl RemoteArgs {
    /// Returns the exit code.
    pub async fn run(self, dirs: &Dirs, out: &mut impl Write, err: &mut impl Write) -> i32 {
        let store = RemoteStore(dirs.config().join("remotes.json"));
        let ssh = Ssh::from_config(dirs);
        match self.command {
            RemoteCommand::Add { host } => add(&ssh, &store, &host, out, err).await,
            RemoteCommand::Sync { host } => match copy_extensions(&ssh, &host).await {
                Ok(()) => {
                    let _ = writeln!(out, "synced {host}");
                    0
                }
                Err(error) => {
                    let _ = writeln!(err, "cannot sync {host}: {error}");
                    1
                }
            },
            RemoteCommand::List => list(&ssh, &store, out).await,
            RemoteCommand::Rm { host } => match forget(&store.0, &host) {
                Ok(false) => {
                    let _ = writeln!(err, "no remote named {host}");
                    1
                }
                Ok(true) => {
                    let _ = writeln!(out, "removed {host}");
                    0
                }
                Err(error) => {
                    let _ = writeln!(err, "cannot write {}: {error}", store.0.display());
                    1
                }
            },
        }
    }
}

fn local_arch() -> &'static str {
    std::env::consts::ARCH
}

async fn sha256(path: &Path) -> Option<String> {
    let output = Command::new("sha256sum").arg(path).output().await.ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.split_whitespace().next().map(str::to_owned)
}

async fn add(
    ssh: &Ssh,
    store: &RemoteStore,
    host: &str,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let Some(arch) = ssh.output(host, &["uname", "-m"]).await else {
        let _ = writeln!(err, "cannot reach {host} over ssh");
        return 1;
    };
    if arch != local_arch() {
        let _ = writeln!(
            err,
            "{host} is {arch}, this machine is {}: the binary cannot be copied",
            local_arch()
        );
        return 1;
    }
    match install_binary(ssh, host).await {
        Ok(()) => {
            let _ = writeln!(out, "binary installed on {host}");
        }
        Err(error) => {
            let _ = writeln!(err, "{error}");
            return 1;
        }
    }
    if ssh
        .output(host, &[REMOTE_BIN, "daemon", "install"])
        .await
        .is_none()
    {
        let _ = writeln!(err, "`tmrw daemon install` failed on {host}");
        return 1;
    }
    if !ssh.interactive(host, &[REMOTE_BIN, "login"]).await {
        let _ = writeln!(err, "`tmrw login` did not complete on {host}");
        return 1;
    }
    if let Err(error) = copy_extensions(ssh, host).await {
        let _ = writeln!(err, "warning: extensions not copied: {error}");
    }
    let mut remotes = store.load();
    if !remotes.hosts.iter().any(|known| known == host) {
        remotes.hosts.push(host.to_owned());
    }
    if let Err(error) = store.save(&remotes) {
        let _ = writeln!(err, "cannot write {}: {error}", store.0.display());
        return 1;
    }
    let _ = writeln!(out, "added {host}");
    0
}

/// Copies this binary to the host through ssh and checks its sha256 there.
async fn install_binary(ssh: &Ssh, host: &str) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let local = sha256(&exe).await.ok_or("sha256sum is missing here")?;
    let staged = format!("{REMOTE_BIN}.new");
    let script = format!(
        "mkdir -p .local/bin && cat > {staged} && chmod 755 {staged} && sha256sum {staged}"
    );
    let file = std::fs::File::open(&exe).map_err(|error| error.to_string())?;
    let output = ssh
        .command(host, &["sh", "-c", &format!("'{script}'")])
        .stdin(file)
        .stderr(Stdio::inherit())
        .output()
        .await
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout);
    if text.split_whitespace().next() != Some(local.as_str()) {
        return Err(format!("the copy on {host} does not match: sha256 differs"));
    }
    ssh.output(host, &["mv", "-f", &staged, REMOTE_BIN])
        .await
        .map(|_| ())
        .ok_or_else(|| format!("cannot put the binary in place on {host}"))
}

/// The host of `~/.ssh/config` that holds `code` from `tmrw daemon --join`, added to the fleet
/// with the extensions of `~/.claude`; its name.
pub(crate) async fn join(dirs: &Dirs, code: &str) -> Result<String, String> {
    if !crate::join::well_formed(code) {
        return Err("the code has six digits".into());
    }
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    let config = std::fs::read_to_string(Path::new(&home).join(".ssh/config")).unwrap_or_default();
    let store = RemoteStore(dirs.config().join("remotes.json"));
    let known = store.load().hosts;
    let candidates: Vec<String> = crate::join::ssh_hosts(&config)
        .into_iter()
        .filter(|host| !known.contains(host))
        .collect();
    if candidates.is_empty() {
        return Err("no host of ~/.ssh/config is left to join".into());
    }
    let ssh = Ssh::from_config(dirs);
    let asks = candidates.iter().map(|host| {
        let ssh = ssh.clone();
        async move {
            let mut command = ssh.command_with(
                &["-o", "BatchMode=yes"],
                host,
                &[REMOTE_BIN, "daemon", "join-check", code],
            );
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let holds = tokio::time::timeout(PROBE, command.status())
                .await
                .is_ok_and(|status| status.is_ok_and(|status| status.success()));
            holds.then(|| host.clone())
        }
    });
    let host = futures::future::join_all(asks)
        .await
        .into_iter()
        .flatten()
        .next()
        .ok_or("no host holds this code: run `tmrw daemon --join` on it again")?;
    if let Err(error) = copy_extensions(&ssh, &host).await {
        tracing::warn!("extensions not copied to {host}: {error}");
    }
    let mut remotes = store.load();
    remotes.hosts.push(host.clone());
    store
        .save(&remotes)
        .map_err(|error| format!("cannot write {}: {error}", store.0.display()))?;
    Ok(host)
}

/// The extensions of `~/.claude` that exist, as a tar stream into the host's `~/.claude`.
async fn copy_extensions(ssh: &Ssh, host: &str) -> Result<(), String> {
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    let folder = Path::new(&home).join(".claude");
    let present: Vec<&str> = EXTENSIONS
        .into_iter()
        .filter(|name| folder.join(name).exists())
        .collect();
    if present.is_empty() {
        return Ok(());
    }
    let mut tar = Command::new("tar");
    tar.arg("-C")
        .arg(&folder)
        .arg("-cf")
        .arg("-")
        .args(&present);
    let tar = tar
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let stdout: Stdio = tar
        .stdout
        .ok_or("no tar output")?
        .try_into()
        .map_err(|error: std::io::Error| error.to_string())?;
    let status = ssh
        .command(
            host,
            &["sh", "-c", "'mkdir -p .claude && tar -C .claude -xf -'"],
        )
        .stdin(stdout)
        .status()
        .await
        .map_err(|error| error.to_string())?;
    status
        .success()
        .then_some(())
        .ok_or_else(|| "tar failed on the host".into())
}

async fn list(ssh: &Ssh, store: &RemoteStore, out: &mut impl Write) -> i32 {
    let remotes = store.load();
    if remotes.hosts.is_empty() {
        let _ = writeln!(out, "no remote: `tmrw remote add <host>`");
        return 0;
    }
    for host in &remotes.hosts {
        let state = tokio::time::timeout(PROBE, async {
            let mut client = ssh.client(host).ok()?;
            let status = client.status().await.ok()?;
            let load = ssh.output(host, &["cat", "/proc/loadavg"]).await;
            Some((status.version, load))
        })
        .await
        .ok()
        .flatten();
        match state {
            Some((version, load)) => {
                let load = load
                    .as_deref()
                    .and_then(|text| text.split_whitespace().next())
                    .unwrap_or("?");
                let _ = writeln!(out, "{host}\tonline\tv{version}\tload {load}");
            }
            None => {
                let _ = writeln!(out, "{host}\toffline");
            }
        }
    }
    0
}
