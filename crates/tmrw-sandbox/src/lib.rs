//! The sandbox of Bash commands, ported from srt, the sandbox runtime of Claude Code (ADR 0010).
//!
//! A command runs under `bwrap`: the host filesystem is read-only except the writable roots, the
//! network namespace is empty, and a seccomp filter refuses to create Unix sockets. The only way
//! out is a proxy on the host (HTTP, `CONNECT` and SOCKS5) that asks the [`Gate`] about each
//! target. A relay inside the sandbox, started by the `tmrw` binary itself ([`run_helper`]),
//! exposes the proxy on `127.0.0.1:3128` and `:1080` and sets `HTTP_PROXY` and `ALL_PROXY` for
//! the command. A tool that ignores them fails instead of reaching the network.

mod config;
mod credentials;
mod env_policy;
mod env_scrub;
mod helper;
mod memory_cap;
mod mounts;
mod protected;
mod proxy;
mod scope;
mod seccomp;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use tokio::net::UnixListener;
use tokio::process::Command;
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;

pub use config::Config;
pub use env_policy::EnvPolicy;
pub use env_scrub::{BWRAP_REQUIRED, EnvScrub};
pub use memory_cap::{MemoryCap, ProcessClass};
pub use protected::ProtectedPaths;
pub use scope::{NotAbsolute, Worktree};

use credentials::Prepared;
pub use credentials::{
    AwsPair, CredentialEntry, CredentialMode, CredentialTarget, Credentials, OnNoMatch, Sigv4Shapes,
};
use mounts::{Layout, Plan, Stubs};
pub use proxy::TlsTerminate;
use proxy::{Injector, Mark, Proxy, Terminator};
use scope::FilesystemScope;
use seccomp::SeccompOptions;

/// What the proxy does with a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Holds why the connection was refused.
    Deny(String),
}

/// What [`Gate::check`] gives: a verdict that may wait, for a person's answer for one.
pub type Checking<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Verdict> + Send + 'a>>;

/// Decides, for each connection the proxy is asked to make, whether it may be made.
pub trait Gate: Send + Sync {
    fn check<'a>(&'a self, host: &'a str, port: u16) -> Checking<'a>;
}

/// A connection the proxy refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    pub host: String,
    pub port: u16,
    pub reason: String,
}

/// Why the sandbox cannot run commands on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable(pub String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The executable that mounts itself in the sandbox as the helper: a program that calls
/// [`run_helper`], or the one [`set_helper`] names. Without one, no sandbox starts: any other
/// program would be run with the helper's arguments (a test binary would take them for filters).
static HELPER: OnceLock<PathBuf> = OnceLock::new();

/// To call first in `main`: when the process was started as the helper, runs it and returns its
/// exit code. `None` means this is a normal start, and the running executable becomes the helper
/// of the sandboxes this process builds.
///
/// The init stage does not return when it succeeds: it becomes the command.
pub fn run_helper() -> Option<u8> {
    if let Some(code) = helper::run_if_requested() {
        return Some(code);
    }
    if let Ok(exe) = std::env::current_exe() {
        set_helper(exe);
    }
    None
}

/// Names the binary that calls [`run_helper`] when it is not the running one. Only the first
/// call counts.
pub fn set_helper(path: impl Into<PathBuf>) {
    let _ = HELPER.set(path.into());
}

pub struct Sandbox {
    fs: FilesystemScope,
    seccomp: SeccompOptions,
    bwrap: PathBuf,
    helper: PathBuf,
    /// Holds the proxy socket and the helper mount point, and goes with the sandbox.
    runtime: tempfile::TempDir,
    proxy: Arc<Proxy>,
    /// The variables that make the commands trust the CA of `tlsTerminate`, and the masked
    /// credentials of `sandbox.credentials`.
    environment: Vec<(String, String)>,
    /// The variables of `sandbox.credentials` the commands do not get.
    removed_vars: Vec<String>,
    /// Why no command can run: a credential entry that must match and does not.
    failure: Option<String>,
    /// What the person is told about the settings the sandbox could not apply.
    notes: Vec<String>,
    serving: OnceCell<JoinHandle<()>>,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Some(task) = self.serving.get() {
            task.abort();
        }
    }
}

/// A command that was started in the sandbox. [`Run::finish`] collects the connections the proxy
/// refused meanwhile. The empty files `bwrap` created on the host go when the run is dropped,
/// finished or not, so that a failure or a cancellation leaves nothing in the project.
pub struct Run {
    mark: Mark,
    proxy: Arc<Proxy>,
    /// Dropped after the command, whatever ended it.
    _stubs: Stubs,
    /// The hosts opened for this command alone.
    grant: Option<u64>,
}

impl Drop for Run {
    fn drop(&mut self) {
        if let Some(id) = self.grant {
            self.proxy.revoke(id);
        }
    }
}

impl Run {
    /// The connections refused while the command ran.
    pub fn finish(self) -> Vec<Blocked> {
        self.proxy.blocked_since(self.mark)
    }
}

impl Sandbox {
    /// Checks that the sandbox works here by running a command in it, with the filter and the
    /// relay: `bwrap` must be installed and allowed to create namespaces.
    pub fn new(config: Config) -> Result<Self, Unavailable> {
        if !cfg!(target_os = "linux") {
            return Err(Unavailable("the sandbox needs Linux".into()));
        }
        let bwrap = find_in_path("bwrap").ok_or_else(|| {
            Unavailable(
                "the sandbox needs bubblewrap: install the `bubblewrap` package (`bwrap` was not \
                 found)"
                    .into(),
            )
        })?;
        let helper = HELPER
            .get()
            .cloned()
            .ok_or_else(|| Unavailable("this program cannot run the sandbox helper".into()))?;
        let runtime = tempfile::Builder::new()
            .prefix("tmrw-sandbox-")
            .tempdir()
            .map_err(|error| {
                Unavailable(format!("cannot create the sandbox directory: {error}"))
            })?;
        std::fs::write(runtime.path().join("helper"), b"").map_err(|error| {
            Unavailable(format!("cannot create the sandbox directory: {error}"))
        })?;
        let Config {
            mut fs,
            seccomp,
            gate,
            tls,
            credentials,
        } = config;
        // A CA that cannot be used leaves the tunnels untouched, not the commands unsandboxed.
        let mut notes = Vec::new();
        let terminator = match tls.map(|tls| Terminator::new(&tls, runtime.path())) {
            Some(Ok(terminator)) => Some(Arc::new(terminator)),
            Some(Err(error)) => {
                notes.push(format!("{error}; TLS tunnels are not terminated"));
                None
            }
            None => None,
        };
        let mut environment: Vec<(String, String)> = terminator
            .as_ref()
            .map(|terminator| terminator.environment())
            .unwrap_or_default()
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value))
            .collect();
        let prepared = Prepared::new(&credentials, runtime.path(), terminator.is_some());
        notes.extend(prepared.notes);
        fs.masked_files = prepared.masked_files;
        fs.deny_read.extend(prepared.denied_files);
        environment.extend(prepared.set_vars);
        let sandbox = Self {
            proxy: Proxy::new(
                gate,
                terminator,
                Injector::new(prepared.secrets, prepared.plaintext)
                    .with_signers(prepared.signers, prepared.sigv4),
            ),
            environment,
            removed_vars: prepared.removed_vars,
            failure: prepared.failure,
            notes,
            fs,
            seccomp,
            bwrap,
            helper,
            runtime,
            serving: OnceCell::new(),
        };
        sandbox.probe()?;
        Ok(sandbox)
    }

    /// The settings the sandbox could not apply, one warning each.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    fn probe(&self) -> Result<(), Unavailable> {
        let plan = self.arguments(&self.fs, "echo tmrw-sandbox-ok");
        let output = std::process::Command::new(&self.bwrap)
            .args(plan.args)
            .stdin(Stdio::null())
            .output();
        drop(plan.stubs);
        let output = output.map_err(|error| Unavailable(format!("cannot run bwrap: {error}")))?;
        if output.status.success() && output.stdout.starts_with(b"tmrw-sandbox-ok") {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.lines().next().unwrap_or("it printed nothing");
        let hint = match detail.contains("Operation not permitted") || detail.contains("namespace")
        {
            // Ubuntu 24.04 restricts unprivileged user namespaces with AppArmor.
            true => ": user namespaces may be restricted (on Ubuntu 24.04, allow them for bwrap)",
            false => "",
        };
        Err(Unavailable(format!(
            "the sandbox cannot start a command ({detail}){hint}"
        )))
    }

    fn arguments(&self, fs: &FilesystemScope, script: &str) -> Plan {
        let mut plan = Plan::build(
            fs,
            &Layout {
                runtime: self.runtime.path(),
                helper: &self.helper,
            },
        );
        let runtime = self.runtime.path();
        plan.args.extend([
            runtime.join("helper").into(),
            helper::INIT.into(),
            runtime.join("proxy.sock").into(),
        ]);
        plan.args.extend(self.seccomp.to_args());
        plan.args
            .extend(["--", "bash", "-c", script].map(OsString::from));
        plan
    }

    /// `bash -c script` inside the sandbox, with the proxy running and the network variables set.
    pub async fn wrap(&self, script: &str) -> std::io::Result<(Command, Run)> {
        self.wrap_in(script, None).await
    }

    /// [`Self::wrap`] for a session in `worktree`, if it is in one: the command starts there and
    /// writes there rather than in the directory the session was launched in.
    pub async fn wrap_in(
        &self,
        script: &str,
        worktree: Option<&Worktree>,
    ) -> std::io::Result<(Command, Run)> {
        self.wrap_with(script, worktree, Vec::new()).await
    }

    /// [`Self::wrap_in`] with `hosts` open to this command alone, until its [`Run`] is dropped.
    pub async fn wrap_with(
        &self,
        script: &str,
        worktree: Option<&Worktree>,
        hosts: Vec<String>,
    ) -> std::io::Result<(Command, Run)> {
        self.serving
            .get_or_try_init(|| async {
                let listener = UnixListener::bind(self.runtime.path().join("proxy.sock"))?;
                Ok::<_, std::io::Error>(tokio::spawn(self.proxy.clone().serve(listener)))
            })
            .await?;
        let plan = match worktree {
            Some(worktree) => self.arguments(&self.fs.in_worktree(worktree), script),
            None => self.arguments(&self.fs, script),
        };
        // `bwrap` creates an empty file where a protected path does not exist yet.
        let mut command = Command::new(&self.bwrap);
        command.args(plan.args).kill_on_drop(true);
        if let Some(failure) = &self.failure {
            return Err(std::io::Error::other(failure.clone()));
        }
        for (name, value) in proxy_environment() {
            command.env(name, value);
        }
        for (name, value) in &self.environment {
            command.env(name, value);
        }
        for name in &self.removed_vars {
            command.env_remove(name);
        }
        let run = Run {
            mark: self.proxy.mark(),
            proxy: self.proxy.clone(),
            _stubs: plan.stubs,
            grant: (!hosts.is_empty()).then(|| self.proxy.grant(hosts)),
        };
        Ok((command, run))
    }
}

/// `HTTP_PROXY` and the others point at the relay inside the sandbox. `localhost` stays direct:
/// a server started in the sandbox is reached in the sandbox.
fn proxy_environment() -> Vec<(&'static str, String)> {
    let http = format!("http://127.0.0.1:{}", helper::HTTP_PORT);
    let socks = format!("socks5h://127.0.0.1:{}", helper::SOCKS_PORT);
    let direct = "localhost,127.0.0.1,::1";
    vec![
        ("HTTP_PROXY", http.clone()),
        ("HTTPS_PROXY", http.clone()),
        ("http_proxy", http.clone()),
        ("https_proxy", http),
        ("ALL_PROXY", socks.clone()),
        ("all_proxy", socks),
        ("NO_PROXY", direct.into()),
        ("no_proxy", direct.into()),
        ("TMRW_SANDBOX", "1".into()),
        ("SANDBOX_RUNTIME", "1".into()),
    ]
}

/// Where `bwrap` is, if the `PATH` has it.
pub fn bwrap_path() -> Option<PathBuf> {
    find_in_path("bwrap")
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|path| path.is_file())
}

/// The note that tells the model, and the user, what the proxy refused.
pub fn blocked_note(blocked: &[Blocked]) -> String {
    let hosts = blocked
        .iter()
        .map(|entry| format!("{}:{} ({})", entry.host, entry.port, entry.reason))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        "{NETWORK_REFUSED} {hosts}. Allow the host in sandbox.network.allowedDomains, or retry \
         with dangerouslyDisableSandbox: true, which needs the sandbox_escape permission."
    )
}

/// Starts the note of [`blocked_note`]; a caller recognizes a refused connection by it.
pub const NETWORK_REFUSED: &str = "Sandbox refused network access to";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_note_names_each_refused_host() {
        let note = blocked_note(&[Blocked {
            host: "example.com".into(),
            port: 443,
            reason: "not allowed".into(),
        }]);
        assert!(note.starts_with(NETWORK_REFUSED));
        assert!(note.contains("example.com:443 (not allowed)"));
    }

    #[test]
    fn a_missing_program_is_not_found_in_path() {
        assert!(find_in_path("no-such-program-tmrw").is_none());
    }
}
