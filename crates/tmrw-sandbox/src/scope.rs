//! What a command may see and write: the filesystem side of the sandbox configuration.

use std::path::{Path, PathBuf};

use crate::protected::ProtectedPaths;

/// A sandbox rule named a path that is not absolute. A rule that cannot be applied must not
/// vanish: the sandbox would open up, so the configuration is refused instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotAbsolute(PathBuf);

impl std::fmt::Display for NotAbsolute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} is not an absolute path", self.0.display())
    }
}

impl std::error::Error for NotAbsolute {}

/// `path`, once it is known to be absolute.
pub(crate) fn absolute(path: &Path) -> Result<PathBuf, NotAbsolute> {
    match path.is_absolute() {
        true => Ok(path.to_path_buf()),
        false => Err(NotAbsolute(path.to_path_buf())),
    }
}

pub(crate) fn absolute_all(paths: &[PathBuf]) -> Result<Vec<PathBuf>, NotAbsolute> {
    paths.iter().map(|path| absolute(path)).collect()
}

/// A git worktree a session works in: where it is, and the git directory of its repository,
/// where a commit made in the worktree writes. Both absolute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    path: PathBuf,
    git_dir: PathBuf,
}

impl Worktree {
    /// # Errors
    /// [`NotAbsolute`] when a path is not absolute.
    pub fn new(path: &Path, git_dir: &Path) -> Result<Self, NotAbsolute> {
        Ok(Self {
            path: absolute(path)?,
            git_dir: absolute(git_dir)?,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The paths a command may read and write. Every path in it is absolute and
/// [`Config`](crate::Config) is the only way to build one, so `mounts` never meets a relative
/// rule. The fields are read by `mounts` alone.
#[derive(Clone)]
pub(crate) struct FilesystemScope {
    /// Where the command starts, and the first writable root.
    pub cwd: PathBuf,
    /// More writable roots: the directories added to the session.
    pub write_roots: Vec<PathBuf>,
    /// `sandbox.filesystem.allowWrite`.
    pub allow_write: Vec<PathBuf>,
    pub deny_write: Vec<PathBuf>,
    pub deny_read: Vec<PathBuf>,
    pub allow_read: Vec<PathBuf>,
    /// Never writable, even inside a writable root.
    pub protected: ProtectedPaths,
    /// `false` is `sandbox.filesystem.disabled`: the network stays isolated, the files do not.
    pub isolated: bool,
    /// Whether `/tmp` and `$TMPDIR` are writable; not for a command confined to `cwd`.
    pub temporary: bool,
    /// `false` leaves `$TMPDIR` out of the writable roots (`exclude_tmpdir_env_var`).
    pub tmpdir: bool,
    /// `false` leaves `/tmp` out of the writable roots (`exclude_slash_tmp`).
    pub slash_tmp: bool,
    /// Whether `cwd` is a writable root; `false` is the read-only mode.
    pub cwd_writable: bool,
    /// Each credential file of `sandbox.credentials` and the sentinel copy mounted over it.
    pub masked_files: Vec<(PathBuf, PathBuf)>,
}

impl FilesystemScope {
    pub fn new(cwd: PathBuf) -> Result<Self, NotAbsolute> {
        let cwd = absolute(&cwd)?;
        Ok(Self {
            protected: ProtectedPaths::for_project(&cwd, None, None)?,
            cwd,
            write_roots: Vec::new(),
            allow_write: Vec::new(),
            deny_write: Vec::new(),
            deny_read: Vec::new(),
            allow_read: Vec::new(),
            isolated: true,
            temporary: true,
            tmpdir: true,
            slash_tmp: true,
            cwd_writable: true,
            masked_files: Vec::new(),
        })
    }

    /// This scope for a command of a session in `worktree`: the command starts there and may
    /// write there, in place of the directory the session was launched in, and in the git
    /// directory of the repository, where a commit writes; the protected paths of the worktree
    /// join the others, the git hooks and config among them.
    pub fn in_worktree(&self, worktree: &Worktree) -> Self {
        let launched = real(&self.cwd);
        let mut write_roots = self
            .write_roots
            .iter()
            .filter(|root| real(root) != launched)
            .cloned()
            .collect::<Vec<_>>();
        write_roots.push(worktree.git_dir.clone());
        let protected = ProtectedPaths::for_project(&worktree.path, None, None)
            .unwrap_or_default()
            .with(&self.protected);
        Self {
            cwd: worktree.path.clone(),
            write_roots,
            protected,
            ..self.clone()
        }
    }
}

/// `path` with its symlinks resolved, or as it is when it cannot be.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}
