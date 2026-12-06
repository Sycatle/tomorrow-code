//! The projects tmrw knows (decision « Projets, groupes et hôtes », 2026-12-06): an explicit
//! registry of repositories with a copy per host, their groups, and the proposals made once.
//! It lives in `registry.json` beside the journal; the first start builds it from what tmrw knew.

pub(crate) mod create;
pub(crate) mod folders;
mod identity;
mod registry;
pub mod route;

use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fs4::{FileExt, TryLockError};

pub use create::{Creator, Detected, GitHub, Runner, System, detect, github_remote};
pub use folders::{Folders, Kind};
pub use identity::{Checkout, ProjectId};
pub use registry::{Answer, Copy, Group, GroupSettings, LOCAL, Project, Proposal, Registry};

/// How long a change of the registry waits for another process to finish its own.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// The file of the registry, in the data folder of tmrw.
#[derive(Clone)]
pub struct RegistryFile {
    data: PathBuf,
    folders: Folders,
}

impl RegistryFile {
    pub fn new(data: &Path, folders: Folders) -> Self {
        Self {
            data: data.to_path_buf(),
            folders,
        }
    }

    /// The registry of this machine's data folder.
    pub fn of_machine(data: &Path) -> Self {
        Self::new(data, Folders::of_machine())
    }

    /// The folder of the data of this machine the registry lives in.
    pub fn data(&self) -> &Path {
        &self.data
    }

    pub fn folders(&self) -> &Folders {
        &self.folders
    }

    fn file(&self) -> PathBuf {
        self.data.join("registry.json")
    }

    /// The registry; on the first start, the one [`Migration`] builds, written at once.
    pub fn load(&self) -> Result<Registry, String> {
        match std::fs::read_to_string(self.file()) {
            Ok(text) => serde_json::from_str(&text)
                .map_err(|error| format!("{}: {error}", self.file().display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let registry = Migration::from_data(&self.data).registry(&self.folders);
                self.save(&registry)?;
                Ok(registry)
            }
            Err(error) => Err(format!("{}: {error}", self.file().display())),
        }
    }

    /// Changes the registry with `change` and writes it back, holding `registry.json.lock`: the
    /// daemon and the TUI never overwrite each other's change. Blocking.
    pub fn update<T>(
        &self,
        change: impl FnOnce(&mut Registry, &Folders) -> Result<T, String>,
    ) -> Result<T, String> {
        let _lock = self.lock()?;
        let mut registry = self.load()?;
        let done = change(&mut registry, &self.folders)?;
        self.save(&registry)?;
        Ok(done)
    }

    /// Adds the repository holding `cwd`, where tmrw is launched; nothing outside a repository.
    /// Whether it was new to the registry (an archived one stays archived and is not new).
    pub fn add_launched(&self, cwd: &Path) -> Result<bool, String> {
        let Some(root) = Checkout::root_of(cwd) else {
            return Ok(false);
        };
        if self.folders.kind(&root) != Kind::Repo {
            return Ok(false);
        }
        self.update(|registry, folders| {
            let known = registry.projects().len();
            registry.add_local(&root, folders)?;
            Ok(registry.projects().len() > known)
        })
    }

    /// The lock is released when the file is closed.
    fn lock(&self) -> Result<File, String> {
        std::fs::create_dir_all(&self.data).map_err(|error| error.to_string())?;
        let path = self.data.join("registry.json.lock");
        let fail = |error: std::io::Error| format!("cannot lock {}: {error}", path.display());
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(fail)?;
        let deadline = Instant::now() + LOCK_TIMEOUT;
        loop {
            match FileExt::try_lock(&file) {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => return Err(fail(error.into())),
            }
        }
    }

    fn save(&self, registry: &Registry) -> Result<(), String> {
        let text = serde_json::to_string_pretty(registry).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(&self.data).map_err(|error| error.to_string())?;
        let temporary = self.data.join("registry.json.tmp");
        std::fs::write(&temporary, text)
            .and_then(|()| std::fs::rename(&temporary, self.file()))
            .map_err(|error| format!("{}: {error}", self.file().display()))
    }
}

/// The group of the folder a session starts in, read once at its start.
#[derive(Clone, Debug)]
pub struct SessionGroup {
    group: Group,
    paths: Vec<PathBuf>,
    at_folder: bool,
}

impl SessionGroup {
    /// The group of the project holding `folder`, or of the group folder `folder` is; reads the
    /// registry of `data` only, none before it exists.
    pub fn of(data: &Path, folder: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(data.join("registry.json")).ok()?;
        let registry: Registry = serde_json::from_str(&text).ok()?;
        let root = Checkout::root_of(folder).unwrap_or_else(|| folder.to_path_buf());
        let group = registry.group_at(&root)?.clone();
        let paths = registry.group_paths(&group);
        let at_folder = group.folder().is_some_and(|known| Path::new(known) == root);
        Some(Self {
            group,
            paths,
            at_folder,
        })
    }

    pub fn group(&self) -> &Group {
        &self.group
    }

    /// The folder of the group, whose `CLAUDE.md`, skills and settings its projects share.
    pub fn folder(&self) -> Option<&Path> {
        self.group.folder().map(Path::new)
    }

    /// The folders here of its projects.
    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Whether the session runs in the folder of the group itself, not in one of its projects.
    pub fn at_folder(&self) -> bool {
        self.at_folder
    }
}

/// What tmrw knew of the projects before the registry: the folders added by hand
/// (`projects.json`) and those the journal saw sessions in.
pub struct Migration {
    added: Vec<String>,
    journal: Vec<String>,
}

impl Migration {
    pub fn new(added: Vec<String>, journal: Vec<String>) -> Self {
        Self { added, journal }
    }

    fn from_data(data: &Path) -> Self {
        let added = std::fs::read_to_string(data.join("projects.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let journal = tmrw_store::Journal::open(data.join("journal.db"))
            .ok()
            .and_then(|journal| journal.session_folders().ok())
            .unwrap_or_default();
        Self::new(added, journal)
    }

    /// The registry: the folders added and the repositories sessions ran in are projects, the
    /// other folders of the journal proposals; the folders that hold projects give the groups.
    pub fn registry(self, folders: &Folders) -> Registry {
        let mut registry = Registry::new();
        for path in &self.added {
            let _ = registry.add_local(Path::new(path), folders);
        }
        let mut containers = Vec::new();
        for path in self.journal {
            let folder = PathBuf::from(&path);
            match folders.kind(&folder) {
                Kind::Repo => {
                    let _ = registry.add_local(&folder, folders);
                }
                Kind::Plain => registry.propose(Proposal::Project { path }),
                Kind::Container => containers.push(folder),
                Kind::LeftOut => {}
            }
        }
        registry.propose_groups(containers, folders);
        registry
    }
}

#[cfg(test)]
mod tests {
    use super::folders::tests::repo;
    use super::*;

    #[test]
    fn the_first_start_imports_the_known_projects_and_proposes_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let workspace = home.join("Workspace");
        let cache = home.join(".cache");
        repo(
            &workspace.join("dev/code"),
            Some("https://github.com/dev/code.git"),
        );
        repo(
            &workspace.join("dev/labs"),
            Some("https://github.com/dev/labs.git"),
        );
        repo(
            &workspace.join("dev/skills"),
            Some("https://github.com/dev/skills.git"),
        );
        repo(&workspace.join("app"), Some("git@github.com:me/app.git"));
        repo(&workspace.join("app/target/tmp/t"), None);
        repo(&cache.join("work/slot"), None);
        std::fs::create_dir_all(workspace.join("notes")).unwrap();
        std::fs::create_dir_all(workspace.join("plain")).unwrap();
        let folders = Folders::new(workspace.clone(), Some(home.clone()), vec![cache.clone()]);
        let path = |p: &Path| p.display().to_string();

        let registry = Migration::new(
            vec![path(&workspace.join("plain"))],
            vec![
                path(&workspace),
                path(&workspace.join("dev")),
                path(&workspace.join("app")),
                path(&workspace.join("app/target/tmp/t")),
                path(&cache.join("work/slot")),
                path(&workspace.join("notes")),
                path(&workspace.join("gone")),
            ],
        )
        .registry(&folders);

        let mut paths = registry.local_paths();
        paths.sort();
        assert_eq!(
            paths,
            [path(&workspace.join("app")), path(&workspace.join("plain"))]
        );
        let keys: Vec<String> = registry.proposals().iter().map(Proposal::key).collect();
        assert_eq!(
            keys,
            [
                format!("project:{}", path(&workspace.join("notes"))),
                format!("group:folder:{}", path(&workspace.join("dev"))),
            ]
        );
        let Proposal::Group { members, org, .. } = &registry.proposals()[1] else {
            panic!("a group");
        };
        assert_eq!(org.as_deref(), Some("dev"));
        assert_eq!(members.len(), 3);
    }

    #[test]
    fn the_registry_is_written_once_and_the_launched_repository_joins_it() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("Workspace");
        repo(&workspace.join("app"), None);
        std::fs::write(
            dir.path().join("projects.json"),
            serde_json::to_string(&[workspace.join("app")]).unwrap(),
        )
        .unwrap();
        let file = RegistryFile::new(dir.path(), Folders::new(workspace.clone(), None, vec![]));
        assert_eq!(file.load().unwrap().projects().len(), 1);
        std::fs::remove_file(dir.path().join("projects.json")).unwrap();
        repo(&workspace.join("other"), None);
        assert!(file.add_launched(&workspace.join("other/src")).unwrap());
        assert!(
            !file.add_launched(&workspace.join("other")).unwrap(),
            "known already"
        );
        assert!(!file.add_launched(&workspace).unwrap());
        assert_eq!(file.load().unwrap().projects().len(), 2);
    }

    #[test]
    fn a_session_finds_its_group_by_project_or_by_the_group_folder() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("Workspace");
        repo(&workspace.join("dev/a"), Some("git@github.com:dev/a.git"));
        repo(&workspace.join("dev/b"), Some("git@github.com:dev/b.git"));
        repo(&workspace.join("solo"), None);
        let data = dir.path().join("data");
        assert!(
            SessionGroup::of(&data, &workspace.join("dev/a")).is_none(),
            "no registry"
        );
        let file = RegistryFile::new(&data, Folders::new(workspace.clone(), None, vec![]));
        file.update(|registry, folders| {
            registry.add_local(&workspace.join("solo"), folders)?;
            registry.propose_groups(vec![workspace.join("dev")], folders);
            let key = registry.proposals()[0].key();
            registry.answer(&key, true, folders)
        })
        .unwrap();
        std::fs::create_dir_all(workspace.join("dev/a/src")).unwrap();
        let inside = SessionGroup::of(&data, &workspace.join("dev/a/src")).unwrap();
        assert!(!inside.at_folder());
        assert_eq!(inside.folder(), Some(workspace.join("dev").as_path()));
        let above = SessionGroup::of(&data, &workspace.join("dev")).unwrap();
        assert!(above.at_folder());
        assert_eq!(above.paths().len(), 2);
        assert!(SessionGroup::of(&data, &workspace.join("solo")).is_none());
    }

    #[test]
    fn concurrent_changes_are_all_kept() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("Workspace");
        for index in 0..8 {
            repo(&workspace.join(format!("p{index}")), None);
        }
        let data = dir.path().join("data");
        let file = RegistryFile::new(&data, Folders::new(workspace.clone(), None, vec![]));
        file.load().unwrap();
        std::thread::scope(|scope| {
            for index in 0..8 {
                let file = RegistryFile::new(&data, Folders::new(workspace.clone(), None, vec![]));
                let folder = workspace.join(format!("p{index}"));
                scope.spawn(move || {
                    file.update(|registry, folders| {
                        let added = registry.add_local(&folder, folders).map(drop);
                        std::thread::sleep(Duration::from_millis(5));
                        added
                    })
                    .unwrap();
                });
            }
        });
        assert_eq!(file.load().unwrap().projects().len(), 8);
    }
}
