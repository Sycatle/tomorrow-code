use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::Gate;
use crate::credentials::Credentials;
use crate::protected::ProtectedPaths;
use crate::proxy::TlsTerminate;
use crate::scope::{FilesystemScope, NotAbsolute, absolute_all};
use crate::seccomp::SeccompOptions;

/// What a sandbox is built from: the files a command may touch, what its seccomp filter lets
/// through, and the [`Gate`] that decides on each connection.
///
/// Every path is checked to be absolute when it is given. The project's protected paths (see
/// [`Config::protect_user_files`]) are in force from [`Config::new`] on.
pub struct Config {
    pub(crate) fs: FilesystemScope,
    pub(crate) seccomp: SeccompOptions,
    pub(crate) gate: Arc<dyn Gate>,
    pub(crate) tls: Option<TlsTerminate>,
    pub(crate) credentials: Credentials,
}

impl Config {
    /// `cwd` is where the command starts, and the first writable root.
    pub fn new(cwd: PathBuf, gate: Arc<dyn Gate>) -> Result<Self, NotAbsolute> {
        Ok(Self {
            fs: FilesystemScope::new(cwd)?,
            seccomp: SeccompOptions::default(),
            gate,
            tls: None,
            credentials: Credentials::default(),
        })
    }

    /// A command that writes in `dir` only, not even in the temporary directories, and reaches
    /// no host: a program run on a file the model chose, such as a PDF renderer.
    pub fn confined(dir: PathBuf) -> Result<Self, NotAbsolute> {
        let mut fs = FilesystemScope::new(dir)?;
        fs.temporary = false;
        Ok(Self {
            fs,
            seccomp: SeccompOptions::default(),
            gate: Arc::new(Offline),
            tls: None,
            credentials: Credentials::default(),
        })
    }

    /// The read-only mode: the working directory is no writable root.
    pub fn read_only(mut self) -> Self {
        self.fs.cwd_writable = false;
        self
    }

    /// Leaves `$TMPDIR` (`exclude_tmpdir_env_var`) and `/tmp` (`exclude_slash_tmp`) out of the
    /// writable roots.
    pub fn exclude_temporary(mut self, tmpdir: bool, slash_tmp: bool) -> Self {
        self.fs.tmpdir &= !tmpdir;
        self.fs.slash_tmp &= !slash_tmp;
        self
    }

    /// Lets every connection through the proxy, for a command the person runs on purpose.
    pub fn open_network(mut self) -> Self {
        self.gate = Arc::new(Online);
        self
    }

    /// `sandbox.network.tlsTerminate`: the proxy reads the TLS tunnels with a CA the commands
    /// trust.
    pub fn tls_terminate(mut self, tls: TlsTerminate) -> Self {
        self.tls = Some(tls);
        self
    }

    /// `sandbox.credentials`: the files and variables the commands see masked or not at all.
    pub fn credentials(mut self, credentials: Credentials) -> Self {
        self.credentials = credentials;
        self
    }

    /// More writable roots: the directories added to the session.
    pub fn write_roots(mut self, paths: &[PathBuf]) -> Result<Self, NotAbsolute> {
        self.fs.write_roots = absolute_all(paths)?;
        Ok(self)
    }

    /// `sandbox.filesystem.allowWrite`.
    pub fn allow_write(mut self, paths: &[PathBuf]) -> Result<Self, NotAbsolute> {
        self.fs.allow_write = absolute_all(paths)?;
        Ok(self)
    }

    pub fn deny_write(mut self, paths: &[PathBuf]) -> Result<Self, NotAbsolute> {
        self.fs.deny_write = absolute_all(paths)?;
        Ok(self)
    }

    pub fn deny_read(mut self, paths: &[PathBuf]) -> Result<Self, NotAbsolute> {
        self.fs.deny_read = absolute_all(paths)?;
        Ok(self)
    }

    pub fn allow_read(mut self, paths: &[PathBuf]) -> Result<Self, NotAbsolute> {
        self.fs.allow_read = absolute_all(paths)?;
        Ok(self)
    }

    /// Hides tmrw's own token files (`secrets`: the login file, the accounts' tokens) from the
    /// commands, on top of `denyRead`. A path the person lists in `allowRead` stays readable:
    /// call this after [`Self::allow_read`].
    pub fn hide_secrets(mut self, secrets: &[PathBuf]) -> Result<Self, NotAbsolute> {
        let hidden = absolute_all(secrets)?
            .into_iter()
            .filter(|path| !self.fs.allow_read.contains(path) && !self.fs.deny_read.contains(path));
        self.fs.deny_read.extend(hidden.collect::<Vec<_>>());
        Ok(self)
    }

    /// Adds to the protected paths of the project the Claude Code config directory and
    /// `~/.claude.json`: none of them is writable, even inside a writable root.
    pub fn protect_user_files(
        mut self,
        home: Option<&Path>,
        config_dir: Option<&Path>,
    ) -> Result<Self, NotAbsolute> {
        self.fs.protected = ProtectedPaths::for_project(&self.fs.cwd, home, config_dir)?;
        Ok(self)
    }

    /// `false` is `sandbox.filesystem.disabled`: the network stays isolated, the files do not.
    pub fn filesystem_isolated(mut self, isolated: bool) -> Self {
        self.fs.isolated = isolated;
        self
    }

    /// `sandbox.network.allowAllUnixSockets`: the seccomp filter lets Unix sockets be created.
    pub fn allow_unix_sockets(mut self, allow: bool) -> Self {
        self.seccomp = self.seccomp.allow_unix_sockets(allow);
        self
    }

    /// `sandbox.allowNestedUserNamespaces`: the filter lets the command create namespaces.
    pub fn allow_nested_userns(mut self, allow: bool) -> Self {
        self.seccomp = self.seccomp.allow_nested_userns(allow);
        self
    }
}

struct Online;

impl crate::Gate for Online {
    fn check<'a>(&'a self, _host: &'a str, _port: u16) -> crate::Checking<'a> {
        Box::pin(std::future::ready(crate::Verdict::Allow))
    }
}

/// Refuses every connection.
struct Offline;

impl crate::Gate for Offline {
    fn check<'a>(&'a self, host: &'a str, port: u16) -> crate::Checking<'a> {
        Box::pin(std::future::ready(crate::Verdict::Deny(format!(
            "{host}:{port}: this command has no network"
        ))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Verdict;

    struct Open;

    impl Gate for Open {
        fn check<'a>(&'a self, _: &'a str, _: u16) -> crate::Checking<'a> {
            Box::pin(std::future::ready(Verdict::Allow))
        }
    }

    fn config(cwd: &str) -> Result<Config, NotAbsolute> {
        Config::new(PathBuf::from(cwd), Arc::new(Open))
    }

    #[test]
    fn a_new_config_already_protects_the_project() {
        let config = config("/work/app").unwrap();
        assert!(
            config
                .fs
                .protected
                .iter()
                .any(|path| path == Path::new("/work/app/.claude"))
        );
    }

    #[test]
    fn the_secrets_are_hidden_unless_allowed_by_name() {
        let secrets = [
            PathBuf::from("/data/auth.json"),
            PathBuf::from("/data/accounts"),
        ];
        let allowed = config("/work")
            .unwrap()
            .deny_read(&[PathBuf::from("/data/auth.json")])
            .unwrap()
            .allow_read(&[PathBuf::from("/data/accounts")])
            .unwrap()
            .hide_secrets(&secrets)
            .unwrap();
        assert_eq!(allowed.fs.deny_read, [PathBuf::from("/data/auth.json")]);
        let hidden = config("/work").unwrap().hide_secrets(&secrets).unwrap();
        assert_eq!(hidden.fs.deny_read, secrets);
        assert!(
            config("/work")
                .unwrap()
                .hide_secrets(&[PathBuf::from("rel")])
                .is_err()
        );
    }

    #[test]
    fn a_relative_path_is_refused_not_dropped() {
        assert!(config("work").is_err());
        let relative = [PathBuf::from("/abs"), PathBuf::from("rel")];
        assert!(config("/work").unwrap().deny_write(&relative).is_err());
        assert!(config("/work").unwrap().deny_read(&relative).is_err());
        assert!(config("/work").unwrap().allow_write(&relative).is_err());
        assert!(config("/work").unwrap().allow_read(&relative).is_err());
        assert!(config("/work").unwrap().write_roots(&relative).is_err());
        let absolute = [PathBuf::from("/abs")];
        assert!(config("/work").unwrap().deny_write(&absolute).is_ok());
    }
}
