//! What a command must not change even inside a writable root.

use std::path::{Path, PathBuf};

use crate::scope::{NotAbsolute, absolute_all};

/// Files and directories of the working directory that a command must not change, since
/// Claude Code or the shell would later run or load them with more rights than the sandbox: the
/// settings, hooks, MCP servers and `.env` files of the project, git hooks and config, and the
/// shell and editor startup files. All absolute.
pub(crate) struct ProtectedPaths(Vec<PathBuf>);

impl ProtectedPaths {
    /// The protected paths of the project in `cwd`, plus the Claude Code config directory,
    /// `~/.claude.json`, `~/.agents` and `~/.config/tmrw` when they are known.
    pub fn for_project(
        cwd: &Path,
        home: Option<&Path>,
        config_dir: Option<&Path>,
    ) -> Result<Self, NotAbsolute> {
        let names = [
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
        let paths = names
            .iter()
            .map(|name| cwd.join(name))
            .chain(env_files)
            .chain(git_files)
            .chain(config_dir.map(Path::to_path_buf))
            .chain(home.map(|home| home.join(".claude.json")))
            .chain(home.map(|home| home.join(".agents")))
            .chain(home.map(|home| home.join(".config").join("tmrw")))
            .collect::<Vec<_>>();
        absolute_all(&paths).map(Self)
    }

    pub fn iter(&self) -> impl Iterator<Item = &PathBuf> {
        self.0.iter()
    }

    #[cfg(test)]
    pub fn only(paths: Vec<PathBuf>) -> Self {
        Self(paths)
    }

    #[cfg(test)]
    fn as_slice(&self) -> &[PathBuf] {
        &self.0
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
