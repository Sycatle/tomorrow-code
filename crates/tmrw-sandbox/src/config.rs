use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::Gate;
use crate::protected::ProtectedPaths;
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
}

impl Config {
    /// `cwd` is where the command starts, and the first writable root.
    pub fn new(cwd: PathBuf, gate: Arc<dyn Gate>) -> Result<Self, NotAbsolute> {
        Ok(Self {
            fs: FilesystemScope::new(cwd)?,
            seccomp: SeccompOptions::default(),
            gate,
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Verdict;

    struct Open;

    impl Gate for Open {
        fn check(&self, _: &str, _: u16) -> Verdict {
            Verdict::Allow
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
