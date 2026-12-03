//! What a command must not change even inside a writable root.

use std::path::{Path, PathBuf};

use crate::scope::{NotAbsolute, absolute, absolute_all};

/// Files and directories of the working directory that a command must not change, since
/// Claude Code or the shell would later run or load them with more rights than the sandbox: the
/// settings, hooks, MCP servers and `.env` files of the project, git hooks and config, and the
/// shell and editor startup files. All absolute.
///
/// The one list of what must not change without a person's say: the sandbox keeps `Bash` out of it,
/// and the policy asks before the file tools touch it.
#[derive(Debug, Clone, Default)]
pub struct ProtectedPaths {
    paths: Vec<PathBuf>,
    /// The project whose `.env.*` files are all protected, whenever they appear.
    project: Option<PathBuf>,
}

/// The names of the project directory that are protected.
const PROJECT_NAMES: [&str; 13] = [
    ".claude",
    ".tmrw",
    ".agents",
    ".mcp.json",
    ".env",
    ".gitconfig",
    ".bashrc",
    ".bash_profile",
    ".zshrc",
    ".zprofile",
    ".profile",
    ".vscode",
    ".idea",
];

impl ProtectedPaths {
    /// The protected paths of the project in `cwd`, plus the Claude Code config directory,
    /// `~/.claude.json`, `~/.agents` and `~/.config/tmrw` when they are known.
    ///
    /// # Errors
    /// [`NotAbsolute`] when one of the paths is not absolute.
    pub fn for_project(
        cwd: &Path,
        home: Option<&Path>,
        config_dir: Option<&Path>,
    ) -> Result<Self, NotAbsolute> {
        let env_files = std::fs::read_dir(cwd)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().starts_with(".env."))
            .map(|name| cwd.join(name));
        let git = cwd.join(".git");
        let git_files = git
            .is_dir()
            .then(|| [git.join("hooks"), git.join("config")])
            .into_iter()
            .flatten();
        let paths = PROJECT_NAMES
            .iter()
            .map(|name| cwd.join(name))
            .chain(env_files)
            .chain(git_files)
            .chain(config_dir.map(Path::to_path_buf))
            .chain(home.map(|home| home.join(".claude.json")))
            .chain(home.map(|home| home.join(".agents")))
            .chain(home.map(|home| home.join(".config").join("tmrw")))
            // The daemon's cards and its configuration: it alone writes them, so that a session
            // cannot edit what runs the other sessions (as Claude Code's jobs and daemon.json).
            .chain(home.map(|home| home.join(".claude").join("jobs")))
            .chain(home.map(|home| home.join(".claude").join("daemon.json")))
            .chain(home.map(|home| home.join(".local").join("state").join("tmrw").join("jobs")))
            .chain(home.map(|home| {
                home.join(".local")
                    .join("state")
                    .join("tmrw")
                    .join("daemon.json")
            }))
            .collect::<Vec<_>>();
        Ok(Self {
            paths: absolute_all(&paths)?,
            project: Some(absolute(cwd)?),
        })
    }

    /// Protects `path` too, e.g. a configuration directory learned later.
    ///
    /// # Errors
    /// [`NotAbsolute`] when `path` is not absolute.
    pub fn add(&mut self, path: &Path) -> Result<(), NotAbsolute> {
        self.paths.push(absolute(path)?);
        Ok(())
    }

    /// These paths and those of `other`; the `.env.*` files that appear later are watched in
    /// this project only.
    pub(crate) fn with(mut self, other: &Self) -> Self {
        for path in &other.paths {
            if !self.paths.contains(path) {
                self.paths.push(path.clone());
            }
        }
        self
    }

    pub fn iter(&self) -> impl Iterator<Item = &PathBuf> {
        self.paths.iter()
    }

    /// Whether `path` is one of the protected paths or lies under one. The `.env.*` files and the
    /// git hooks and config of the project count even when they did not exist yet at construction.
    pub fn covers(&self, path: &Path) -> bool {
        if self
            .paths
            .iter()
            .any(|protected| path.starts_with(protected))
        {
            return true;
        }
        let Some(project) = &self.project else {
            return false;
        };
        let Ok(inside) = path.strip_prefix(project) else {
            return false;
        };
        let mut parts = inside.components().map(|part| part.as_os_str());
        match (parts.next(), parts.next()) {
            (Some(first), _) if first.to_string_lossy().starts_with(".env.") => true,
            (Some(first), Some(second)) => {
                first == ".git" && (second == "hooks" || second == "config")
            }
            _ => false,
        }
    }

    #[cfg(test)]
    pub fn only(paths: Vec<PathBuf>) -> Self {
        Self {
            paths,
            project: None,
        }
    }

    #[cfg(test)]
    fn as_slice(&self) -> &[PathBuf] {
        &self.paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_paths_cover_the_settings_and_the_env_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        std::fs::write(dir.path().join(".env.local"), "").unwrap();
        let protected = ProtectedPaths::for_project(dir.path(), None, None).unwrap();
        let paths = protected.as_slice();
        for name in [
            ".claude",
            ".tmrw",
            ".agents",
            ".env",
            ".env.local",
            ".git/hooks",
            ".git/config",
        ] {
            assert!(paths.contains(&dir.path().join(name)), "{name}");
        }
        let empty = tempfile::tempdir().unwrap();
        let no_git = ProtectedPaths::for_project(empty.path(), None, None).unwrap();
        assert!(
            !no_git
                .as_slice()
                .iter()
                .any(|path| path.ends_with(".git/hooks"))
        );
    }

    #[test]
    fn covers_what_lies_under_a_protected_path_and_files_that_come_later() {
        let dir = tempfile::tempdir().unwrap();
        let protected = ProtectedPaths::for_project(dir.path(), None, None).unwrap();
        let under = |name: &str| dir.path().join(name);
        for name in [
            ".tmrw/tmrw.local.jsonc",
            ".claude/settings.json",
            ".env",
            ".env.production",
            ".git/hooks/pre-commit",
            ".git/config",
        ] {
            assert!(protected.covers(&under(name)), "{name}");
        }
        for name in ["src/main.rs", ".environment", ".git/HEAD", "a/.env.local"] {
            assert!(!protected.covers(&under(name)), "{name}");
        }
        assert!(!protected.covers(Path::new("/elsewhere/.env")));
    }

    #[test]
    fn a_directory_added_later_is_covered() {
        let dir = tempfile::tempdir().unwrap();
        let mut protected = ProtectedPaths::for_project(dir.path(), None, None).unwrap();
        protected.add(Path::new("/home/me/.claude")).unwrap();
        assert!(protected.covers(Path::new("/home/me/.claude/settings.json")));
        assert!(protected.add(Path::new("rel")).is_err());
    }

    #[test]
    fn the_user_files_are_protected_when_known() {
        let dir = tempfile::tempdir().unwrap();
        let home = Path::new("/home/user");
        let config = Path::new("/home/user/.claude");
        let protected = ProtectedPaths::for_project(dir.path(), Some(home), Some(config)).unwrap();
        assert!(protected.iter().any(|path| path == config));
        assert!(
            protected
                .iter()
                .any(|path| path == Path::new("/home/user/.claude.json"))
        );
        assert!(
            protected
                .iter()
                .any(|path| path == Path::new("/home/user/.agents"))
        );
        assert!(
            protected
                .iter()
                .any(|path| path == Path::new("/home/user/.config/tmrw"))
        );
    }

    #[test]
    fn a_relative_project_is_refused_instead_of_dropping_its_rules() {
        assert!(ProtectedPaths::for_project(Path::new("work"), None, None).is_err());
        let dir = tempfile::tempdir().unwrap();
        assert!(ProtectedPaths::for_project(dir.path(), Some(Path::new("home")), None).is_err());
    }
}
