//! The sandbox of Bash commands, ported from srt, the sandbox runtime of Claude Code (ADR 0010).
//!
//! A command runs under `bwrap`: the host filesystem is read-only except the writable roots, the
//! network namespace is empty, and a seccomp filter refuses to create Unix sockets. The only way
//! out is a proxy on the host (HTTP, `CONNECT` and SOCKS5) that asks the [`Gate`] about each
//! target. A relay inside the sandbox, started by the `tmrw` binary itself ([`run_helper`]),
//! exposes the proxy on `127.0.0.1:3128` and `:1080` and sets `HTTP_PROXY` and `ALL_PROXY` for
//! the command. A tool that ignores them fails instead of reaching the network.

mod helper;
mod mounts;
mod proxy;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use tokio::net::UnixListener;
use tokio::process::Command;
use tokio::sync::OnceCell;
use tokio::task::JoinHandle;

pub use helper::run_if_requested as run_helper;
pub use mounts::protected_paths;

/// What the proxy does with a connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Holds why the connection was refused.
    Deny(String),
}

/// Decides, for each connection the proxy is asked to make, whether it may be made.
pub trait Gate: Send + Sync {
    fn check(&self, host: &str, port: u16) -> Verdict;
}

/// A connection the proxy refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    pub host: String,
    pub port: u16,
    pub reason: String,
}

pub struct Config {
    /// Where the command starts, and the first writable root.
    pub cwd: PathBuf,
    /// More writable roots: the directories added to the session.
    pub write_roots: Vec<PathBuf>,
    /// `sandbox.filesystem.allowWrite`: absolute paths.
    pub allow_write: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub allow_read: Vec<PathBuf>,
    /// Never writable, even inside a writable root: see [`protected_paths`].
    pub protected: Vec<PathBuf>,
    /// `false` is `sandbox.filesystem.disabled`: the network stays isolated, the files do not.
    pub filesystem: bool,
    /// `sandbox.network.allowAllUnixSockets`: the seccomp filter lets Unix sockets be created.
    pub allow_unix_sockets: bool,
    /// `sandbox.allowNestedUserNamespaces`: the filter lets the command create namespaces.
    pub allow_nested_userns: bool,
    pub gate: Arc<dyn Gate>,
}

/// Why the sandbox cannot run commands on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable(pub String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The executable that mounts itself in the sandbox as the helper: the running binary, unless
/// the program that embeds the sandbox is not one that calls [`run_helper`] (a test, say).
static HELPER: OnceLock<PathBuf> = OnceLock::new();

/// Names the binary that calls [`run_helper`] when it is not the running one. Only the first
/// call counts.
pub fn set_helper(path: impl Into<PathBuf>) {
    let _ = HELPER.set(path.into());
}

pub struct Sandbox {
    config: Config,
    bwrap: PathBuf,
    helper: PathBuf,
    /// Holds the proxy socket and the helper mount point, and goes with the sandbox.
    runtime: tempfile::TempDir,
    proxy: Arc<proxy::Proxy>,
    serving: OnceCell<JoinHandle<()>>,
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Some(task) = self.serving.get() {
            task.abort();
        }
    }
}

/// A command that was started in the sandbox: [`Sandbox::finish`] collects what it left.
pub struct Run {
    mark: usize,
    stubs: Vec<PathBuf>,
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
            .or_else(|| std::env::current_exe().ok())
            .ok_or_else(|| Unavailable("cannot find the sandbox helper executable".into()))?;
        let runtime = tempfile::Builder::new()
            .prefix("tmrw-sandbox-")
            .tempdir()
            .map_err(|error| {
                Unavailable(format!("cannot create the sandbox directory: {error}"))
            })?;
        std::fs::write(runtime.path().join("helper"), b"").map_err(|error| {
            Unavailable(format!("cannot create the sandbox directory: {error}"))
        })?;
        let sandbox = Self {
            proxy: proxy::Proxy::new(config.gate.clone()),
            config,
            bwrap,
            helper,
            runtime,
            serving: OnceCell::new(),
        };
        sandbox.probe()?;
        Ok(sandbox)
    }

    fn probe(&self) -> Result<(), Unavailable> {
        let plan = self.arguments("echo tmrw-sandbox-ok");
        let output = std::process::Command::new(&self.bwrap)
            .args(plan.args)
            .stdin(Stdio::null())
            .output();
        remove_stubs(&plan.stubs);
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

    fn arguments(&self, script: &str) -> mounts::Plan {
        let mut plan = mounts::plan(
            &self.config,
            &mounts::Layout {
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
        if self.config.allow_unix_sockets {
            plan.args.push("--allow-unix-sockets".into());
        }
        if self.config.allow_nested_userns {
            plan.args.push("--allow-nested-userns".into());
        }
        plan.args
            .extend(["--", "bash", "-c", script].map(OsString::from));
        plan
    }

    /// `bash -c script` inside the sandbox, with the proxy running and the network variables set.
    pub async fn wrap(&self, script: &str) -> std::io::Result<(Command, Run)> {
        self.serving
            .get_or_try_init(|| async {
                let listener = UnixListener::bind(self.runtime.path().join("proxy.sock"))?;
                Ok::<_, std::io::Error>(tokio::spawn(self.proxy.clone().serve(listener)))
            })
            .await?;
        let plan = self.arguments(script);
        // `bwrap` creates an empty file where a protected path does not exist yet.
        let mut command = Command::new(&self.bwrap);
        command.args(plan.args).kill_on_drop(true);
        for (name, value) in proxy_environment() {
            command.env(name, value);
        }
        let run = Run {
            mark: self.proxy.mark(),
            stubs: plan.stubs,
        };
        Ok((command, run))
    }

    /// The connections refused while the command ran, then removes the files `bwrap` left.
    pub fn finish(&self, run: Run) -> Vec<Blocked> {
        remove_stubs(&run.stubs);
        self.proxy.blocked_since(run.mark)
    }
}

fn remove_stubs(stubs: &[PathBuf]) {
    for stub in stubs {
        let empty =
            std::fs::symlink_metadata(stub).is_ok_and(|meta| meta.is_file() && meta.len() == 0);
        if empty {
            let _ = std::fs::remove_file(stub);
        }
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
    use std::path::Path;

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

    #[test]
    fn protected_paths_cover_the_settings_and_the_env_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".env.local"), "").unwrap();
        let paths = protected_paths(dir.path(), None, None);
        for name in [
            ".claude",
            ".tmrw",
            ".env",
            ".env.local",
            ".git/hooks",
            ".git/config",
        ] {
            assert!(paths.contains(&dir.path().join(name)), "{name}");
        }
        let no_git = protected_paths(tempfile::tempdir().unwrap().path(), None, None);
        assert!(!no_git.iter().any(|path| path.ends_with(".git/hooks")));
    }

    #[test]
    fn mounts_make_the_root_read_only_and_bind_the_writable_roots() {
        struct Open;
        impl Gate for Open {
            fn check(&self, _: &str, _: u16) -> Verdict {
                Verdict::Allow
            }
        }
        let cwd = tempfile::tempdir().unwrap();
        let cwd_path = cwd.path().canonicalize().unwrap();
        std::fs::write(cwd_path.join(".env"), "").unwrap();
        let config = Config {
            cwd: cwd_path.clone(),
            write_roots: Vec::new(),
            allow_write: Vec::new(),
            deny_write: Vec::new(),
            deny_read: Vec::new(),
            allow_read: Vec::new(),
            protected: vec![cwd_path.join(".env"), cwd_path.join(".claude")],
            filesystem: true,
            allow_unix_sockets: false,
            allow_nested_userns: false,
            gate: Arc::new(Open),
        };
        let runtime = tempfile::tempdir().unwrap();
        let plan = mounts::plan(
            &config,
            &mounts::Layout {
                runtime: runtime.path(),
                helper: Path::new("/usr/bin/true"),
            },
        );
        let args = plan
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let has = |sequence: &[&str]| args.windows(sequence.len()).any(|w| w == sequence);
        let path = cwd_path.to_string_lossy();
        assert!(has(&["--ro-bind", "/", "/"]));
        assert!(has(&["--unshare-net"]));
        assert!(has(&["--bind", &path, &path]));
        assert!(has(&[
            "--ro-bind",
            &format!("{path}/.env"),
            &format!("{path}/.env")
        ]));
        // `.claude` does not exist: it is mounted over so that a command cannot create it.
        assert!(has(&["--ro-bind", "/dev/null", &format!("{path}/.claude")]));
        assert_eq!(plan.stubs, [cwd_path.join(".claude")]);
        // The protected paths come after the bind of the working directory.
        let bind_at = args.iter().position(|arg| arg == "--bind").unwrap();
        let env_at = args
            .iter()
            .position(|arg| *arg == format!("{path}/.env"))
            .unwrap();
        assert!(bind_at < env_at);

        let open = Config {
            filesystem: false,
            ..config
        };
        let plan = mounts::plan(
            &open,
            &mounts::Layout {
                runtime: runtime.path(),
                helper: Path::new("/usr/bin/true"),
            },
        );
        assert!(plan.args.iter().any(|arg| arg == "--bind"));
        assert!(plan.stubs.is_empty());
    }
}
