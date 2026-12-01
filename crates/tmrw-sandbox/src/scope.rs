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

/// The paths a command may read and write. Every path in it is absolute and
/// [`Config`](crate::Config) is the only way to build one, so `mounts` never meets a relative
/// rule. The fields are read by `mounts` alone.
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
        })
    }
}
