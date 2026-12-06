//! How a project comes in, the same from the CLI, the TUI and the web: a new folder of the
//! workspace (or of a group), an existing folder, or a clone; each goes through the registry.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::RegistryFile;
use super::identity::{Checkout, ProjectId};

/// Runs the programs a project needs (`git`, `gh`); tests put their own in its place.
pub trait Runner: Send + Sync {
    fn run(&self, dir: &Path, program: &str, args: &[&str]) -> Result<(), String> {
        self.output(dir, program, args).map(drop)
    }

    /// What the program prints.
    fn output(&self, dir: &Path, program: &str, args: &[&str]) -> Result<String, String>;
}

/// The programs of the machine. Blocking.
pub struct System;

impl Runner for System {
    fn output(&self, dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
        let output = Command::new(program)
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| format!("{program}: {error}"))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
        }
    }
}

/// The GitHub repository a new project gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitHub {
    Off,
    /// In the org of the group, else the account `gh` is logged in with.
    OfGroup,
    Org(String),
}

/// What a folder holds that tmrw uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detected {
    pub ok: bool,
    pub text: String,
}

/// Brings projects in: makes or clones the folder, then registers it, in its group if any.
pub struct Creator<'a> {
    file: &'a RegistryFile,
    runner: &'a dyn Runner,
}

impl<'a> Creator<'a> {
    pub fn new(file: &'a RegistryFile, runner: &'a dyn Runner) -> Self {
        Self { file, runner }
    }

    /// A new folder `name` in the folder of `group`, else the workspace, with git when `git` or
    /// a GitHub repository is asked, and a starting `CLAUDE.md` when `claude_md`.
    pub fn create(
        &self,
        name: &str,
        group: Option<&str>,
        git: bool,
        github: GitHub,
        claude_md: bool,
    ) -> Result<(ProjectId, PathBuf), String> {
        let name = plain(name)?;
        let (group, parent, org) = self.place(group)?;
        let folder = parent.join(name);
        std::fs::create_dir_all(&parent)
            .map_err(|error| format!("{}: {error}", parent.display()))?;
        std::fs::create_dir(&folder).map_err(|error| format!("{}: {error}", folder.display()))?;
        if claude_md {
            std::fs::write(folder.join("CLAUDE.md"), format!("# {name}\n"))
                .map_err(|error| error.to_string())?;
        }
        if git || github != GitHub::Off {
            self.runner.run(&folder, "git", &["init", "--quiet"])?;
        }
        let owner = match github {
            GitHub::Off => None,
            GitHub::OfGroup => Some(org),
            GitHub::Org(org) => Some(Some(org)),
        };
        if let Some(owner) = owner {
            let repo = owner.map_or_else(|| name.to_owned(), |org| format!("{org}/{name}"));
            self.runner.run(
                &folder,
                "gh",
                &[
                    "repo",
                    "create",
                    &repo,
                    "--private",
                    "--source",
                    ".",
                    "--remote",
                    "origin",
                ],
            )?;
        }
        self.register(&folder, group)
    }

    /// Registers the folder `path` (the root of its repository when it is in one), in `group`.
    pub fn add(&self, path: &Path, group: Option<&str>) -> Result<(ProjectId, PathBuf), String> {
        if !path.is_dir() {
            return Err(format!("{} is not a folder", path.display()));
        }
        let folder = Checkout::root_of(path).unwrap_or_else(|| path.to_path_buf());
        let (group, _, _) = self.place(group)?;
        self.register(&folder, group)
    }

    /// Clones `repo` (a URL, or `org/repo` through `gh`) in the folder of `group`, else of the
    /// group of its org, else the workspace, and registers it there.
    pub fn clone(&self, repo: &str, group: Option<&str>) -> Result<(ProjectId, PathBuf), String> {
        let repo = repo.trim();
        let url = repo.contains("://") || repo.starts_with("git@");
        let org = if url {
            ProjectId::of_remote(repo).and_then(|id| id.org().map(str::to_owned))
        } else {
            repo.split_once('/').map(|(org, _)| org.to_owned())
        };
        let name = repo
            .trim_end_matches('/')
            .rsplit(['/', ':'])
            .next()
            .unwrap_or(repo)
            .trim_end_matches(".git");
        let name = plain(name)?;
        let group = match (group, &org) {
            (Some(group), _) => Some(group.to_owned()),
            (None, Some(org)) => self
                .file
                .load()?
                .group_of_org(org)
                .map(|group| group.id().to_owned()),
            (None, None) => None,
        };
        let (group, parent, _) = self.place(group.as_deref())?;
        let folder = parent.join(name);
        if folder.exists() {
            return Err(format!("{} already exists", folder.display()));
        }
        std::fs::create_dir_all(&parent)
            .map_err(|error| format!("{}: {error}", parent.display()))?;
        let target = folder.display().to_string();
        if url {
            self.runner
                .run(&parent, "git", &["clone", "--quiet", repo, &target])?;
        } else {
            self.runner
                .run(&parent, "gh", &["repo", "clone", repo, &target])?;
        }
        self.register(&folder, group)
    }

    /// The repositories (`org/name`) of the GitHub org of `group` that are not projects yet.
    pub fn org_repos(&self, group: &str) -> Result<Vec<String>, String> {
        let registry = self.file.load()?;
        let found = registry
            .group(group)
            .ok_or_else(|| format!("no group {group}"))?;
        let org = found
            .org()
            .ok_or_else(|| format!("{} is linked to no GitHub org", found.name()))?
            .to_owned();
        let listed = self.runner.output(
            self.file.folders().workspace(),
            "gh",
            &[
                "repo",
                "list",
                &org,
                "--limit",
                "200",
                "--json",
                "nameWithOwner",
            ],
        )?;
        let repos: Vec<serde_json::Value> =
            serde_json::from_str(&listed).map_err(|error| format!("gh repo list: {error}"))?;
        let mut names: Vec<String> = repos
            .iter()
            .filter_map(|repo| repo["nameWithOwner"].as_str().map(str::to_owned))
            .filter(|name| {
                let id = format!("github.com/{}", name.to_lowercase());
                !registry
                    .projects()
                    .iter()
                    .any(|project| project.id().as_str().to_lowercase() == id)
            })
            .collect();
        names.sort();
        Ok(names)
    }

    /// Clones `repo` of the org of `group` (`name`, or `org/name`) in the folder of the group.
    pub fn clone_in_group(&self, repo: &str, group: &str) -> Result<(ProjectId, PathBuf), String> {
        let repo = repo.trim();
        let repo = match repo.contains('/') || repo.contains(':') {
            true => repo.to_owned(),
            false => {
                let registry = self.file.load()?;
                let found = registry
                    .group(group)
                    .ok_or_else(|| format!("no group {group}"))?;
                let org = found
                    .org()
                    .ok_or_else(|| format!("{} is linked to no GitHub org", found.name()))?;
                format!("{org}/{repo}")
            }
        };
        self.clone(&repo, Some(group))
    }

    /// The id of `group`, the folder its projects go in (the workspace without one) and its org.
    fn place(
        &self,
        group: Option<&str>,
    ) -> Result<(Option<String>, PathBuf, Option<String>), String> {
        let workspace = self.file.folders().workspace().to_path_buf();
        let Some(key) = group else {
            return Ok((None, workspace, None));
        };
        let registry = self.file.load()?;
        let group = registry
            .group(key)
            .ok_or_else(|| format!("no group {key}"))?;
        let folder = group.folder().map_or(workspace, PathBuf::from);
        Ok((
            Some(group.id().to_owned()),
            folder,
            group.org().map(str::to_owned),
        ))
    }

    fn register(
        &self,
        folder: &Path,
        group: Option<String>,
    ) -> Result<(ProjectId, PathBuf), String> {
        let id = self.file.update(|registry, folders| {
            let id = registry.add_local(folder, folders)?;
            if let Some(group) = &group {
                registry.join(group, &id)?;
            }
            Ok(id)
        })?;
        Ok((id, folder.to_path_buf()))
    }
}

/// `name` as a folder: one plain segment.
fn plain(name: &str) -> Result<&str, String> {
    let name = name.trim();
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\'])
        && Path::new(name).components().count() == 1;
    if ok {
        Ok(name)
    } else {
        Err(format!("{name:?} is not a folder name"))
    }
}

/// What the folder holds that tmrw uses: git, GitHub, `.claude/`, `CLAUDE.md`, a backlog.
pub fn detect(folder: &Path) -> Vec<Detected> {
    let line = |ok: bool, text: String| Detected { ok, text };
    let mut found = Vec::new();
    match std::fs::read_to_string(folder.join(".git/HEAD")) {
        Ok(head) => {
            let branch = head
                .trim()
                .strip_prefix("ref: refs/heads/")
                .unwrap_or("detached HEAD")
                .to_owned();
            found.push(line(true, format!("git · branch {branch}")));
            match github_remote(folder) {
                Some(repo) => found.push(line(true, format!("GitHub: {repo}"))),
                None => found.push(line(false, "no GitHub repository".to_owned())),
            }
        }
        Err(_) => found.push(line(false, "no git: tmrw can initialize it".to_owned())),
    }
    if folder.join(".claude").is_dir() {
        found.push(line(true, ".claude/".to_owned()));
    } else {
        found.push(line(false, "no .claude/".to_owned()));
    }
    if folder.join("CLAUDE.md").is_file() {
        found.push(line(true, "CLAUDE.md".to_owned()));
    }
    if folder.join(tmrw_work::BacklogFile::DEFAULT).is_file() {
        found.push(line(true, tmrw_work::BacklogFile::DEFAULT.to_owned()));
    }
    found
}

/// `owner/repo` of the first GitHub remote of `.git/config`.
pub fn github_remote(folder: &Path) -> Option<String> {
    let config = std::fs::read_to_string(folder.join(".git/config")).ok()?;
    config.lines().find_map(|line| {
        let url = line.trim().strip_prefix("url = ")?;
        let path = url
            .strip_prefix("git@github.com:")
            .or_else(|| url.strip_prefix("https://github.com/"))
            .or_else(|| url.strip_prefix("ssh://git@github.com/"))?;
        Some(
            path.trim_end_matches('/')
                .trim_end_matches(".git")
                .to_owned(),
        )
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use super::super::Folders;
    use super::super::folders::tests::repo;
    use super::*;

    /// Plays `git init` and the clones on the disk, and keeps every call; no network.
    #[derive(Default)]
    pub(crate) struct Fake {
        pub(crate) calls: Mutex<Vec<String>>,
        /// What `gh repo list` prints.
        pub(crate) listing: String,
    }

    impl Runner for Fake {
        fn output(&self, dir: &Path, program: &str, args: &[&str]) -> Result<String, String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("{program} {}", args.join(" ")));
            match (program, args) {
                ("git", ["init", ..]) => repo(dir, None),
                ("git", ["clone", _, url, target]) => repo(Path::new(target), Some(url)),
                ("gh", ["repo", "clone", name, target]) => {
                    repo(
                        Path::new(target),
                        Some(&format!("git@github.com:{name}.git")),
                    );
                }
                ("gh", ["repo", "list", ..]) => return Ok(self.listing.clone()),
                _ => {}
            }
            Ok(String::new())
        }
    }

    fn file(dir: &Path) -> RegistryFile {
        let workspace = dir.join("Workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        RegistryFile::new(&dir.join("data"), Folders::new(workspace, None, vec![]))
    }

    #[test]
    fn new_add_and_clone_go_through_the_registry_and_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let file = file(dir.path());
        let workspace = dir.path().join("Workspace");
        repo(&workspace.join("dev/a"), Some("git@github.com:dev/a.git"));
        repo(&workspace.join("dev/b"), Some("git@github.com:dev/b.git"));
        file.update(|registry, folders| {
            registry.propose_groups(vec![workspace.join("dev")], folders);
            let key = registry.proposals()[0].key();
            registry.answer(&key, true, folders)
        })
        .unwrap();
        let fake = Fake::default();
        let creator = Creator::new(&file, &fake);

        let (_, made) = creator
            .create("neuf", Some("dev"), true, GitHub::OfGroup, true)
            .unwrap();
        assert_eq!(made, workspace.join("dev/neuf"));
        assert!(made.join("CLAUDE.md").is_file());
        let (_, alone) = creator
            .create("solo", None, false, GitHub::Off, false)
            .unwrap();
        assert_eq!(alone, workspace.join("solo"));
        assert!(!alone.join(".git").exists());
        assert!(
            creator
                .create("../out", None, false, GitHub::Off, false)
                .is_err()
        );
        assert!(
            creator
                .create("x", Some("nope"), false, GitHub::Off, false)
                .is_err()
        );

        let (id, cloned) = creator.clone("dev/c", None).unwrap();
        assert_eq!(cloned, workspace.join("dev/c"), "the group of the org");
        assert_eq!(id.as_str(), "github.com/dev/c");
        let (_, other) = creator
            .clone("https://github.com/me/tool.git", None)
            .unwrap();
        assert_eq!(other, workspace.join("tool"));
        assert!(creator.clone("dev/c", None).is_err());

        std::fs::create_dir_all(workspace.join("notes/sub")).unwrap();
        let (_, added) = creator.add(&workspace.join("notes"), None).unwrap();
        assert_eq!(added, workspace.join("notes"));

        assert_eq!(
            *fake.calls.lock().unwrap(),
            [
                "git init --quiet",
                "gh repo create dev/neuf --private --source . --remote origin",
                format!("gh repo clone dev/c {}", workspace.join("dev/c").display()).as_str(),
                format!(
                    "git clone --quiet https://github.com/me/tool.git {}",
                    workspace.join("tool").display()
                )
                .as_str(),
            ]
        );
        let registry = file.load().unwrap();
        assert_eq!(registry.projects().len(), 7);
        assert_eq!(registry.groups()[0].projects().len(), 4);
        assert_eq!(github_remote(&cloned).as_deref(), Some("dev/c"));
    }

    #[test]
    fn a_group_linked_to_an_org_lists_its_repositories_not_cloned_and_clones_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = file(dir.path());
        let workspace = dir.path().join("Workspace");
        repo(&workspace.join("dev/a"), Some("git@github.com:dev/a.git"));
        repo(&workspace.join("dev/b"), Some("git@github.com:dev/b.git"));
        repo(&workspace.join("x/y"), None);
        repo(&workspace.join("x/z"), None);
        file.update(|registry, folders| {
            registry.propose_groups(vec![workspace.join("dev"), workspace.join("x")], folders);
            for key in registry
                .proposals()
                .iter()
                .map(|p| p.key())
                .collect::<Vec<_>>()
            {
                registry.answer(&key, true, folders)?;
            }
            Ok(())
        })
        .unwrap();
        let fake = Fake {
            listing:
                r#"[{"nameWithOwner":"dev/c"},{"nameWithOwner":"dev/A"},{"nameWithOwner":"dev/b"}]"#
                    .to_owned(),
            ..Fake::default()
        };
        let creator = Creator::new(&file, &fake);
        assert_eq!(creator.org_repos("dev").unwrap(), ["dev/c"]);
        assert!(creator.org_repos("x").is_err(), "no org");
        let (_, cloned) = creator.clone_in_group("c", "dev").unwrap();
        assert_eq!(cloned, workspace.join("dev/c"));
        assert!(creator.clone_in_group("w", "x").is_err());
        assert!(fake.calls.lock().unwrap()[0].starts_with("gh repo list dev "));
    }
}
