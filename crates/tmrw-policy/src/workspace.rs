//! Where the session works: the working directory, the directories added to it, the ones the
//! model may read, and what a relative path or `~` means.

use std::path::{Path, PathBuf};

use crate::path::{self, PatternContext};

/// Directories as given and with symlinks resolved, without repeats.
#[derive(Debug, Clone, Default)]
struct DirectorySet(Vec<PathBuf>);

impl DirectorySet {
    fn add(&mut self, directory: &Path) {
        for root in [path::resolve(directory), directory.to_path_buf()] {
            if !self.0.contains(&root) {
                self.0.push(root);
            }
        }
    }

    fn contains(&self, path: &Path) -> bool {
        self.0.iter().any(|directory| path.starts_with(directory))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Workspace {
    cwd: PathBuf,
    home: Option<PathBuf>,
    /// The working directory and the additional directories.
    working: DirectorySet,
    /// Directories whose files may be read, never edited, without asking: what tmrw itself writes
    /// for the model to read.
    read: DirectorySet,
}

impl Workspace {
    pub(crate) fn new(cwd: &Path, home: Option<&Path>) -> Self {
        let mut workspace = Self {
            cwd: cwd.to_path_buf(),
            home: home.map(Path::to_path_buf),
            working: DirectorySet::default(),
            read: DirectorySet::default(),
        };
        workspace.add_directory(cwd);
        workspace
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub(crate) fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    /// Makes a tool input absolute without touching the disk.
    pub(crate) fn absolute(&self, raw: &str) -> PathBuf {
        path::absolute(raw, &self.cwd, self.home())
    }

    /// What a path rule anchored at `anchor` is read against.
    pub(crate) fn pattern_context<'a>(&'a self, anchor: &'a Path) -> PatternContext<'a> {
        PatternContext {
            anchor,
            cwd: &self.cwd,
            home: self.home(),
        }
    }

    pub(crate) fn add_directory(&mut self, directory: &Path) {
        let directory = self.absolute(&directory.to_string_lossy());
        self.working.add(&directory);
    }

    pub(crate) fn add_read_directory(&mut self, directory: &Path) {
        self.read.add(directory);
    }

    pub(crate) fn in_working_directories(&self, path: &Path) -> bool {
        self.working.contains(path)
    }

    pub(crate) fn in_read_directories(&self, path: &Path) -> bool {
        self.read.contains(path)
    }

    /// The directories commands may write to besides the temporary ones.
    pub(crate) fn write_roots(&self) -> &[PathBuf] {
        &self.working.0
    }
}
