//! Where the session works: the working directory, the directories added to it, the ones the
//! model may read, and what a relative path or `~` means.

use std::path::{Path, PathBuf};

use tmrw_config::project_root;
use tmrw_sandbox::ProtectedPaths;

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

/// Whether commands in the sandbox may write to a working directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writable {
    Yes,
    No,
}

#[derive(Debug, Clone)]
pub(crate) struct Workspace {
    cwd: PathBuf,
    /// Where the session's shell is now, when a `cd` moved it from `cwd`: the relative paths of
    /// a call are resolved there, as Claude Code does.
    current: Option<PathBuf>,
    root: PathBuf,
    home: Option<PathBuf>,
    /// The working directory and the additional directories.
    working: DirectorySet,
    /// The working directories commands may write to in the sandbox: those a repository's
    /// settings add are left out, since only the user can loosen the sandbox.
    writable: DirectorySet,
    /// The directories added beside the working directory, absolute, in the order they came.
    added: Vec<PathBuf>,
    /// Directories whose files may be read, never edited, without asking: what tmrw itself writes
    /// for the model to read.
    read: DirectorySet,
    /// What no mode but bypass lets a file tool change without asking: the list of the sandbox,
    /// for the directories as given and for where symlinks lead.
    protected: Vec<ProtectedPaths>,
    /// The git worktree the session works in, if it entered one: under it, only the protected
    /// paths of the worktree count, since it may lie in a protected folder of the project
    /// (`.claude/worktrees`).
    worktree: Option<Worktree>,
}

/// A worktree, as given and with symlinks resolved, with its own protected paths.
#[derive(Debug, Clone)]
struct Worktree {
    roots: DirectorySet,
    protected: Vec<ProtectedPaths>,
}

impl Workspace {
    pub(crate) fn new(cwd: &Path, home: Option<&Path>) -> Self {
        let absolute =
            |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let home_abs = home.map(absolute);
        let root = absolute(&project_root(cwd, home));
        // The settings of the project sit in its root, which may be above the working directory.
        let mut projects = Vec::new();
        for project in [absolute(cwd), root.clone()] {
            for known in [path::resolve(&project), project] {
                if !projects.contains(&known) {
                    projects.push(known);
                }
            }
        }
        let protected = projects
            .iter()
            .filter_map(|project| {
                ProtectedPaths::for_project(project, home_abs.as_deref(), None).ok()
            })
            .collect();
        let mut workspace = Self {
            cwd: cwd.to_path_buf(),
            current: None,
            root,
            home: home.map(Path::to_path_buf),
            working: DirectorySet::default(),
            writable: DirectorySet::default(),
            added: Vec::new(),
            read: DirectorySet::default(),
            protected,
            worktree: None,
        };
        workspace.admit(cwd, Writable::Yes);
        workspace
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The root of the project, where its settings files are read (see [`project_root`]).
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    /// Makes a tool input absolute without touching the disk, from where the shell is.
    pub(crate) fn absolute(&self, raw: &str) -> PathBuf {
        path::absolute(raw, self.current.as_ref().unwrap_or(&self.cwd), self.home())
    }

    /// This workspace with the session's shell in `current`.
    pub(crate) fn at(&self, current: &Path) -> Self {
        Self {
            current: Some(current.to_path_buf()),
            ..self.clone()
        }
    }

    /// What a path rule anchored at `anchor` is read against.
    pub(crate) fn pattern_context<'a>(&'a self, anchor: &'a Path) -> PatternContext<'a> {
        PatternContext {
            anchor,
            cwd: &self.cwd,
            home: self.home(),
        }
    }

    /// Adds a working directory. A repository's (`Writable::No`) is one for the file tools only:
    /// commands in the sandbox do not write to it.
    pub(crate) fn add_directory(&mut self, directory: &Path, writable: Writable) {
        let directory = self.admit(directory, writable);
        if let Some(directory) = directory {
            self.added.push(directory);
        }
    }

    /// Adds a directory of `--add-dir`, checked as Claude Code checks it: one that does not exist,
    /// or that the working directories already hold, is left out in silence; a file is refused
    /// with Claude Code's words.
    pub(crate) fn add_cli_directory(&mut self, directory: &Path) -> Result<(), String> {
        let absolute = self.absolute(&directory.to_string_lossy());
        match std::fs::metadata(&absolute) {
            Err(_) => Ok(()),
            Ok(meta) if !meta.is_dir() => Err(format!(
                "{} is not a directory. Did you mean to add the parent directory {}?",
                directory.display(),
                absolute.parent().unwrap_or(&absolute).display()
            )),
            Ok(_) => {
                self.add_directory(&absolute, Writable::Yes);
                Ok(())
            }
        }
    }

    /// Makes `directory` a working directory: its absolute path when the working directories did
    /// not hold it yet.
    fn admit(&mut self, directory: &Path, writable: Writable) -> Option<PathBuf> {
        let directory = self.absolute(&directory.to_string_lossy());
        let new = !self.working.contains(&directory);
        self.working.add(&directory);
        if writable == Writable::Yes {
            self.writable.add(&directory);
        }
        new.then_some(directory)
    }

    /// The directories added beside the working directory, in the order they came.
    pub(crate) fn added(&self) -> &[PathBuf] {
        &self.added
    }

    pub(crate) fn add_read_directory(&mut self, directory: &Path) {
        self.read.add(directory);
    }

    /// Adds a configuration directory of the person (`~/.claude`, `~/.config/tmrw`) to the
    /// protected paths. A relative one is made absolute first.
    pub(crate) fn protect(&mut self, directory: &Path) {
        let directory = std::path::absolute(directory).unwrap_or_else(|_| directory.to_path_buf());
        for known in &mut self.protected {
            // An error means a path that is not absolute, and `absolute` made it one.
            let _ = known.add(&directory);
            let _ = known.add(&path::resolve(&directory));
        }
    }

    /// This workspace for a session in the git worktree `worktree` (absolute): the worktree is
    /// its working directory in place of the one the session was launched in, the directories
    /// added to the session stay, and under the worktree its own protected paths count.
    pub(crate) fn in_worktree(&self, worktree: &Path) -> Self {
        let cwd = std::path::absolute(&self.cwd).unwrap_or_else(|_| self.cwd.clone());
        let launched = [path::resolve(&cwd), cwd];
        let moved = |set: &DirectorySet| {
            let mut moved = DirectorySet::default();
            moved.add(worktree);
            for directory in &set.0 {
                if !launched.contains(directory) && !moved.0.contains(directory) {
                    moved.0.push(directory.clone());
                }
            }
            moved
        };
        let mut roots = DirectorySet::default();
        roots.add(worktree);
        let protected = roots
            .0
            .iter()
            .filter_map(|root| ProtectedPaths::for_project(root, self.home.as_deref(), None).ok())
            .collect();
        Self {
            cwd: worktree.to_path_buf(),
            current: None,
            working: moved(&self.working),
            writable: moved(&self.writable),
            worktree: Some(Worktree { roots, protected }),
            ..self.clone()
        }
    }

    /// Whether a file tool must ask before changing `requested`, or what it leads to.
    pub(crate) fn is_protected(&self, requested: &Path, resolved: &Path) -> bool {
        [requested, resolved]
            .iter()
            .any(|path| match &self.worktree {
                Some(worktree) if worktree.roots.contains(path) => {
                    worktree.protected.iter().any(|known| known.covers(path))
                }
                _ => self.protected.iter().any(|known| known.covers(path)),
            })
    }

    pub(crate) fn in_working_directories(&self, path: &Path) -> bool {
        self.working.contains(path)
    }

    pub(crate) fn in_read_directories(&self, path: &Path) -> bool {
        self.read.contains(path)
    }

    /// The working directory and the added ones, as given and with symlinks resolved.
    pub(crate) fn working_directories(&self) -> &[PathBuf] {
        &self.working.0
    }

    /// The directories commands may write to besides the temporary ones.
    pub(crate) fn write_roots(&self) -> &[PathBuf] {
        &self.writable.0
    }
}
