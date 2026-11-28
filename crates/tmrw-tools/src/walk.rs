use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

const VCS_DIRS: [&str; 5] = [".git", ".svn", ".hg", ".bzr", ".jj"];

/// Walks `root` honoring `.gitignore` even outside a git repository. Hidden files are included,
/// version-control metadata is not.
pub(crate) fn walker(root: &Path) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| {
            let is_dir = entry.file_type().is_some_and(|kind| kind.is_dir());
            !(is_dir && VCS_DIRS.iter().any(|name| entry.file_name() == *name))
        });
    builder
}

/// Paths under the session directory are shown relative to it.
pub(crate) fn display(cwd: &Path, path: &Path) -> String {
    path.strip_prefix(cwd).unwrap_or(path).display().to_string()
}

pub(crate) fn resolve(cwd: &Path, path: Option<String>) -> PathBuf {
    path.map_or_else(|| cwd.to_path_buf(), |path| cwd.join(path))
}
