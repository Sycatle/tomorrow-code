//! `tmrw remote add|list|rm`: the hosts whose daemon this one reaches over SSH (ADR 0002, D5 and
//! D6). The transport is `ssh <host> tmrw daemon connect`, a stdio bridge to the socket of the
//! remote daemon: SSH and the uid are the whole authentication, no token and no TCP port.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use clap::{Args, Subcommand};
use serde::{Deserialize, Serialize};
use tmrw_config::{Config, Dirs, Lang, Localized};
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
    /// Set up a host over SSH (signed binary of its architecture, service, automatic updates,
    /// accounts chosen here) and remember it; run again, it updates what is out of date
    Add {
        /// The host as `ssh` names it (`user@host`, or an alias of ~/.ssh/config)
        host: String,
        /// The release channel of the binary and of the host's updates; this machine's by default
        #[arg(long)]
        channel: Option<String>,
        /// Copy this machine's `-dev+…` build (same architecture) instead of a release
        #[arg(long)]
        dev: bool,
        /// An account of this machine to send, as `provider/name` (repeatable); asked when absent
        /// and the terminal is interactive, none otherwise
        #[arg(long, value_name = "PROVIDER/NAME")]
        account: Vec<String>,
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
}

const UNREACHABLE: Localized = Localized::new(
    "compte délégué : le poste {} est injoignable",
    "delegated account: the workstation {} is unreachable",
);

/// The holder of the delegated accounts of this host, the machine that sent them, reached over
/// the SSH bridge to its daemon (`account.token`). The token comes back on the bridge's stdout,
/// never in a command line.
#[derive(Debug)]
pub struct SshHolder {
    ssh: Ssh,
    lang: Lang,
}

impl SshHolder {
    pub fn new(dirs: &Dirs, lang: Lang) -> Self {
        Self {
            ssh: Ssh::from_config(dirs),
            lang,
        }
    }
}

impl tmrw_provider::TokenHolder for SshHolder {
    fn fresh<'a>(
        &'a self,
        holder: &'a str,
        account: &'a tmrw_provider::Account,
    ) -> futures::future::BoxFuture<'a, Result<tmrw_provider::AccessToken, String>> {
        Box::pin(async move {
            let ask = async {
                let mut client = self.ssh.client(holder).map_err(|error| error.to_string())?;
                let answer = client
                    .call(
                        crate::daemon::protocol::ACCOUNT_TOKEN,
                        serde_json::json!({ "provider": account.provider, "name": account.name }),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                match (answer["access"].as_str(), answer["expires"].as_u64()) {
                    (Some(access), Some(expires)) if !access.is_empty() => {
                        Ok(tmrw_provider::AccessToken {
                            access: tmrw_provider::Secret::new(access),
                            expires,
                        })
                    }
                    _ => Err("the holder sent no token".to_owned()),
                }
            };
            tokio::time::timeout(PROBE, ask)
                .await
                .map_err(|_| format!("{holder} did not answer"))?
        })
    }

    fn unreachable(&self, holder: &str) -> String {
        UNREACHABLE.fill(self.lang, &[&holder])
    }
}

impl RemoteArgs {
    /// Returns the exit code.
    pub async fn run(self, dirs: &Dirs, out: &mut impl Write, err: &mut impl Write) -> i32 {
        let store = RemoteStore(dirs.config().join("remotes.json"));
        let ssh = Ssh::from_config(dirs);
        match self.command {
            RemoteCommand::Add {
                host,
                channel,
                dev,
                account,
            } => {
                let channel = channel.unwrap_or_else(|| crate::update::channel_name(dirs));
                let accounts = match account.is_empty() && std::io::stdin().is_terminal() {
                    true => choose_accounts(dirs, out),
                    false => account,
                };
                match add(
                    dirs,
                    &host,
                    &channel,
                    dev,
                    &accounts,
                    &mut std::io::stdout(),
                )
                .await
                {
                    Ok(line) => {
                        let _ = writeln!(out, "{line}");
                        0
                    }
                    Err(error) => {
                        let _ = writeln!(err, "Error: {error}");
                        1
                    }
                }
            }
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

/// The shell of a host over the `ssh` of tmrw; the script and its input go through stdin and
/// one quoted `sh -c`, so no secret lands in a command line.
struct HostShell<'a> {
    ssh: &'a Ssh,
    host: &'a str,
}

impl crate::bootstrap::Shell for HostShell<'_> {
    async fn run(&self, script: &str, input: &[u8]) -> Result<String, String> {
        use tokio::io::AsyncWriteExt;
        let quoted = format!("sh -c '{}'", script.replace('\'', "'\\''"));
        let mut child = self
            .ssh
            .command(self.host, &[&quoted])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("cannot run ssh: {error}"))?;
        let mut stdin = child.stdin.take().ok_or("no stdin for ssh")?;
        let write = async {
            let written = stdin.write_all(input).await;
            drop(stdin);
            written
        };
        let (written, output) = tokio::join!(write, child.wait_with_output());
        let output = output.map_err(|error| error.to_string())?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            let error = error.lines().last().unwrap_or("").trim();
            return Err(match error.is_empty() {
                true => format!(
                    "{} failed on {}",
                    script.split_whitespace().next().unwrap_or("sh"),
                    self.host
                ),
                false => error.to_owned(),
            });
        }
        written.map_err(|error| error.to_string())?;
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// The accounts of this machine, as `provider/name`.
fn local_accounts(dirs: &Dirs) -> Vec<tmrw_provider::Account> {
    tmrw_provider::AccountRegistry::new(dirs.accounts_registry())
        .load()
        .map(|registry| registry.accounts)
        .unwrap_or_default()
}

/// Asks which accounts to send, none by default.
fn choose_accounts(dirs: &Dirs, out: &mut impl Write) -> Vec<String> {
    let accounts = local_accounts(dirs);
    if accounts.is_empty() {
        return Vec::new();
    }
    let _ = writeln!(
        out,
        "Accounts of this machine to send (sent over SSH, encrypted):"
    );
    for (index, account) in accounts.iter().enumerate() {
        let _ = writeln!(
            out,
            "  {}. {}/{}",
            index + 1,
            account.provider,
            account.name
        );
    }
    let _ = write!(out, "Numbers separated by spaces, empty for none: ");
    let _ = out.flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    line.split(|c: char| c.is_whitespace() || c == ',')
        .filter_map(|word| word.parse::<usize>().ok())
        .filter_map(|number| accounts.get(number.checked_sub(1)?))
        .map(|account| format!("{}/{}", account.provider, account.name))
        .collect()
}

/// Bootstraps `host` (`crate::bootstrap`), copies the extensions, remembers it and checks that
/// its daemon answers; the line that says so.
pub(crate) async fn add(
    dirs: &Dirs,
    host: &str,
    channel: &str,
    dev: bool,
    accounts: &[String],
    out: &mut (dyn Write + Send),
) -> Result<String, String> {
    let known = local_accounts(dirs);
    let holder = crate::daemon::system::hostname();
    let mut transfers = Vec::new();
    for id in accounts {
        let account = known
            .iter()
            .find(|account| format!("{}/{}", account.provider, account.name) == *id)
            .ok_or_else(|| format!("no account {id} here"))?;
        transfers.push(match crate::bootstrap::Transfer::delegates(account) {
            true => {
                let token = tmrw_provider::issue_access(account)
                    .await
                    .map_err(|error| format!("{id}: {}", error.message))?;
                crate::bootstrap::Transfer::delegation(account, token, &holder)?
            }
            false => crate::bootstrap::Transfer::of(account)?,
        });
    }
    let ssh = Ssh::from_config(dirs);
    let shell = HostShell { ssh: &ssh, host };
    let local = crate::bootstrap::LocalBuild::current()?;
    let plan = crate::bootstrap::Plan {
        channel: channel.to_owned(),
        dev,
        accounts: transfers,
    };
    let report = crate::bootstrap::Bootstrap::new(&shell, &crate::update::SignedReleases, &local)
        .run(&plan, out)
        .await
        .map_err(|error| format!("{host}: {error}"))?;
    for (id, error) in &report.failed_accounts {
        let _ = writeln!(out, "warning: account {id} not registered: {error}");
    }
    if plan.accounts.is_empty() {
        let _ = writeln!(
            out,
            "no account sent: `ssh {host} {REMOTE_BIN} login` signs it in"
        );
    }
    if let Err(error) = copy_extensions(&ssh, host).await {
        let _ = writeln!(out, "warning: extensions not copied: {error}");
    }
    let store = RemoteStore(dirs.config().join("remotes.json"));
    let mut remotes = store.load();
    if !remotes.hosts.iter().any(|known| known == host) {
        remotes.hosts.push(host.to_owned());
    }
    store
        .save(&remotes)
        .map_err(|error| format!("cannot write {}: {error}", store.0.display()))?;
    let online = tokio::time::timeout(PROBE, async {
        let mut client = ssh.client(host).ok()?;
        client.status().await.ok().map(|status| status.version)
    })
    .await
    .ok()
    .flatten();
    Ok(match online {
        Some(version) => format!("added {host}: online, v{version}"),
        None => format!(
            "added {host} (tmrw {}), its daemon does not answer yet",
            report.version
        ),
    })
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
