//! What a folder of the disk is to the registry: a project, a folder that only holds projects, or
//! one to leave out (gone, temporary, cache, build tree).

use std::path::{Path, PathBuf};

use super::identity::Checkout;

/// How the registry reads the folders of the machine: the workspace and the places that are never
/// projects.
#[derive(Clone)]
pub struct Folders {
    workspace: PathBuf,
    home: Option<PathBuf>,
    left_out: Vec<PathBuf>,
}

/// What a folder is.
#[derive(Debug, PartialEq, Eq)]
pub enum Kind {
    /// A git checkout.
    Repo,
    /// A folder that holds projects and nothing of its own: never a project.
    Container,
    /// A plain folder, a project only when added explicitly.
    Plain,
    /// Gone, temporary, a cache or a build tree.
    LeftOut,
}

impl Folders {
    pub fn new(workspace: PathBuf, home: Option<PathBuf>, left_out: Vec<PathBuf>) -> Self {
        Self {
            workspace,
            home,
            left_out,
        }
    }

    /// The folders of this machine: `$TMRW_WORKSPACE`, else the `workspace` setting, else
    /// `~/Workspace`, else the home as the workspace; the temporary and cache folders left out.
    pub fn of_machine() -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let chosen = std::env::var_os("TMRW_WORKSPACE")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                let dirs = tmrw_config::Dirs::from_env().ok()?;
                let effective = tmrw_config::SettingsStore::open(
                    tmrw_config::Schema::builtin(),
                    home.as_deref().unwrap_or(Path::new("/")),
                    dirs.config(),
                )
                .get("workspace", None)
                .ok()?;
                effective.decided_by()?;
                Some(expand(effective.value()?.as_str()?, home.as_deref()))
            });
        let workspace = match (chosen, &home) {
            (Some(chosen), _) => chosen,
            (None, Some(home)) if home.join("Workspace").is_dir() => home.join("Workspace"),
            (None, Some(home)) => home.clone(),
            (None, None) => PathBuf::from("/"),
        };
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".cache")));
        let left_out = [
            Some(std::env::temp_dir()),
            Some(PathBuf::from("/tmp")),
            cache,
        ]
        .into_iter()
        .flatten()
        .collect();
        Self::new(workspace, home, left_out)
    }

    /// `path` as a folder of this machine: `~` is the home.
    pub fn expand(&self, path: &str) -> PathBuf {
        expand(path, self.home.as_deref())
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn kind(&self, folder: &Path) -> Kind {
        let left_out = !folder.is_dir()
            || self.left_out.iter().any(|dir| folder.starts_with(dir))
            || folder.components().any(|part| part.as_os_str() == "target");
        if left_out {
            Kind::LeftOut
        } else if Checkout::at(folder).is_some() {
            Kind::Repo
        } else if self.above_workspace(folder) || !self.repos_in(folder).is_empty() {
            Kind::Container
        } else {
            Kind::Plain
        }
    }

    /// The workspace, the home and their parents: they hold projects, never one.
    fn above_workspace(&self, folder: &Path) -> bool {
        self.workspace.starts_with(folder)
            || self
                .home
                .as_deref()
                .is_some_and(|home| home.starts_with(folder))
    }

    /// Whether `folder` may be a group: a folder of the workspace, below it.
    pub fn may_group(&self, folder: &Path) -> bool {
        folder.starts_with(&self.workspace)
            && !self.above_workspace(folder)
            && self.kind(folder) == Kind::Container
    }

    /// The checkouts right under `folder`, by path.
    pub fn repos_in(&self, folder: &Path) -> Vec<PathBuf> {
        let mut repos: Vec<PathBuf> = std::fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| !name.starts_with('.'))
            })
            .filter(|path| path.is_dir() && Checkout::at(path).is_some())
            .collect();
        repos.sort();
        repos
    }
}

/// `path` with a leading `~` made the home folder.
fn expand(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home.to_path_buf(),
        (Some(rest), Some(home)) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => PathBuf::from(path),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A git checkout at `path`, with `origin` when given.
    pub(crate) fn repo(path: &Path, origin: Option<&str>) {
        std::fs::create_dir_all(path.join(".git")).unwrap();
        let config = origin
            .map(|url| format!("[remote \"origin\"]\n\turl = {url}\n"))
            .unwrap_or_default();
        std::fs::write(path.join(".git/config"), config).unwrap();
    }

    #[test]
    fn a_folder_of_repositories_is_a_container_never_a_project() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let workspace = home.join("Workspace");
        repo(&workspace.join("solo"), None);
        repo(&workspace.join("org/a"), None);
        repo(&workspace.join("org/b"), None);
        std::fs::create_dir_all(workspace.join("notes")).unwrap();
        repo(&workspace.join("solo/target/debug/x"), None);
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let folders = Folders::new(workspace.clone(), Some(home.clone()), vec![cache.clone()]);

        assert_eq!(folders.kind(&workspace), Kind::Container);
        assert_eq!(folders.kind(&home), Kind::Container);
        assert_eq!(folders.kind(&workspace.join("org")), Kind::Container);
        assert_eq!(folders.kind(&workspace.join("solo")), Kind::Repo);
        assert_eq!(folders.kind(&workspace.join("notes")), Kind::Plain);
        assert_eq!(folders.kind(&workspace.join("gone")), Kind::LeftOut);
        assert_eq!(folders.kind(&cache), Kind::LeftOut);
        assert_eq!(
            folders.kind(&workspace.join("solo/target/debug/x")),
            Kind::LeftOut
        );
        assert!(folders.may_group(&workspace.join("org")));
        assert!(!folders.may_group(&workspace));
        assert_eq!(folders.repos_in(&workspace.join("org")).len(), 2);
        assert_eq!(folders.expand("~/Workspace/app"), workspace.join("app"));
        assert_eq!(folders.expand("~"), home);
        assert_eq!(folders.expand("/abs/~x"), PathBuf::from("/abs/~x"));
        assert_eq!(folders.expand("~other/x"), PathBuf::from("~other/x"));
    }
}
