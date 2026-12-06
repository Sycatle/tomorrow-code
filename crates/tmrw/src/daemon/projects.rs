//! The projects the person adds from the web (`GET /api/discover`, `AddProject`): what the
//! workspace folder holds, and the projects of the registry, which the page shows even before a
//! session ran there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tmrw_web_types::{Detection, Discovery, FoundFolder, NewProject};

/// The most folders the dialog offers.
const FOLDERS: usize = 30;
/// How long `gh` may take to list the repositories.
const GH_WAIT: Duration = Duration::from_secs(15);

/// The projects of the daemon: those of the registry on this machine (`registry.json`).
pub(super) struct ProjectList {
    file: crate::projects::RegistryFile,
}

impl ProjectList {
    pub(super) fn new(data: &Path) -> Self {
        Self {
            file: crate::projects::RegistryFile::of_machine(data),
        }
    }

    #[cfg(test)]
    fn with(data: &Path, folders: crate::projects::Folders) -> Self {
        Self {
            file: crate::projects::RegistryFile::new(data, folders),
        }
    }

    pub(super) fn registry(&self) -> &crate::projects::RegistryFile {
        &self.file
    }

    /// The folders of the projects here, archived ones left out.
    pub(super) fn paths(&self) -> Vec<String> {
        self.file
            .load()
            .map(|registry| registry.local_paths())
            .unwrap_or_default()
    }

    pub(super) fn add(&self, path: &Path) -> Result<(), String> {
        self.file
            .update(|registry, folders| registry.add_local(path, folders).map(drop))
    }
}

/// The registry as the page reads it.
pub(super) fn view(registry: &crate::projects::Registry) -> tmrw_web_types::ProjectRegistry {
    use crate::projects::Proposal;
    let projects = registry
        .projects()
        .iter()
        .map(|project| tmrw_web_types::RegisteredProject {
            id: project.id().as_str().to_owned(),
            name: project.name().to_owned(),
            repo: project.is_repo(),
            copies: project
                .copies()
                .iter()
                .map(|copy| tmrw_web_types::ProjectCopy {
                    host: copy.host().to_owned(),
                    path: copy.path().to_owned(),
                })
                .collect(),
            archived: project.archived(),
            group: registry
                .group_of(project.id())
                .map(|group| group.id().to_owned()),
        })
        .collect();
    let groups = registry
        .groups()
        .iter()
        .map(|group| tmrw_web_types::ProjectGroup {
            id: group.id().to_owned(),
            name: group.name().to_owned(),
            folder: group.folder().map(str::to_owned),
            org: group.org().map(str::to_owned),
            projects: group
                .projects()
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect(),
        })
        .collect();
    let proposals = registry
        .proposals()
        .iter()
        .map(|proposal| match proposal {
            Proposal::Project { path } => tmrw_web_types::ProjectProposal {
                key: proposal.key(),
                group: false,
                name: Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.clone()),
                folder: Some(path.clone()),
                org: None,
                members: Vec::new(),
            },
            Proposal::Group {
                name,
                folder,
                org,
                members,
            } => tmrw_web_types::ProjectProposal {
                key: proposal.key(),
                group: true,
                name: name.clone(),
                folder: folder.clone(),
                org: org.clone(),
                members: members.clone(),
            },
        })
        .collect();
    tmrw_web_types::ProjectRegistry {
        projects,
        groups,
        proposals,
    }
}

/// The workspace folder: `~/Workspace` when it exists, else the home.
pub(super) fn workspace(home: &Path) -> PathBuf {
    let usual = home.join("Workspace");
    if usual.is_dir() {
        usual
    } else {
        home.to_path_buf()
    }
}

/// The folders of `workspace` that are not projects yet, with what each holds, and `repos` to
/// clone.
pub(super) fn discover(workspace: &Path, known: &[String], repos: Vec<String>) -> Discovery {
    let mut folders: Vec<FoundFolder> = std::fs::read_dir(workspace)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.starts_with('.'))
        })
        .filter(|path| !known.iter().any(|id| Path::new(id) == path))
        .map(|path| FoundFolder {
            detected: detect(&path),
            path: path.display().to_string(),
        })
        .collect();
    folders.sort_by(|a, b| a.path.cmp(&b.path));
    folders.truncate(FOLDERS);
    Discovery {
        workspace: workspace.display().to_string(),
        folders,
        repos,
    }
}

/// What the folder holds that tmrw uses: git, GitHub, `.claude/`, `CLAUDE.md`, a backlog.
fn detect(folder: &Path) -> Vec<Detection> {
    let line = |ok: bool, text: String| Detection { ok, text };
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
pub(super) fn github_remote(folder: &Path) -> Option<String> {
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

/// The repositories of the account `gh` is logged in with; none without `gh`.
pub(super) async fn repos() -> Vec<String> {
    let run = tokio::process::Command::new("gh")
        .args(["repo", "list", "--limit", "30", "--json", "nameWithOwner"])
        .kill_on_drop(true)
        .output();
    let Ok(Ok(output)) = tokio::time::timeout(GH_WAIT, run).await else {
        return Vec::new();
    };
    serde_json::from_slice::<Vec<serde_json::Value>>(&output.stdout)
        .unwrap_or_default()
        .iter()
        .filter_map(|repo| repo["nameWithOwner"].as_str().map(str::to_owned))
        .collect()
}

/// `AddProject`: opens a folder, creates one in the workspace, or clones a repository there,
/// then keeps it in the list; the folder of the project.
pub(super) async fn add(
    list: &ProjectList,
    workspace: &Path,
    source: NewProject,
) -> Result<PathBuf, String> {
    let folder = match source {
        NewProject::Open { path } => {
            let folder = PathBuf::from(path);
            if !folder.is_dir() {
                return Err(format!("{} is not a folder", folder.display()));
            }
            folder
        }
        NewProject::Create {
            name,
            git,
            github,
            claude_md,
        } => {
            let folder = workspace.join(plain(&name)?);
            std::fs::create_dir(&folder)
                .map_err(|error| format!("{}: {error}", folder.display()))?;
            if claude_md {
                std::fs::write(folder.join("CLAUDE.md"), format!("# {name}\n"))
                    .map_err(|error| error.to_string())?;
            }
            if git || github {
                run(&folder, "git", &["init", "--quiet"]).await?;
            }
            if github {
                run(
                    &folder,
                    "gh",
                    &[
                        "repo",
                        "create",
                        plain(&name)?,
                        "--private",
                        "--source",
                        ".",
                    ],
                )
                .await?;
            }
            folder
        }
        NewProject::Clone { repo } => {
            let name = repo.rsplit('/').next().unwrap_or(&repo);
            let folder = workspace.join(plain(name)?);
            if folder.exists() {
                return Err(format!("{} already exists", folder.display()));
            }
            let target = folder.display().to_string();
            run(workspace, "gh", &["repo", "clone", &repo, &target]).await?;
            folder
        }
    };
    list.add(&folder)?;
    Ok(folder)
}

/// `name` as a folder of the workspace: one plain segment.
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

async fn run(dir: &Path, program: &str, args: &[&str]) -> Result<(), String> {
    let output = tokio::process::Command::new(program)
        .args(args)
        .current_dir(dir)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("{program}: {error}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_created_project_is_kept_and_no_longer_offered() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("Workspace");
        std::fs::create_dir_all(workspace.join("old/.git")).unwrap();
        std::fs::write(workspace.join("old/.git/HEAD"), "ref: refs/heads/dev\n").unwrap();
        std::fs::write(
            workspace.join("old/.git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:me/old.git\n",
        )
        .unwrap();
        let folders = crate::projects::Folders::new(workspace.clone(), None, Vec::new());
        let list = ProjectList::with(dir.path(), folders);

        let found = discover(&workspace, &[], Vec::new());
        assert_eq!(found.folders.len(), 1);
        let texts: Vec<&str> = found.folders[0]
            .detected
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(texts[..2], ["git · branch dev", "GitHub: me/old"]);

        let made = add(
            &list,
            &workspace,
            NewProject::Create {
                name: "neuf".into(),
                git: true,
                github: false,
                claude_md: true,
            },
        )
        .await
        .unwrap();
        assert!(made.join(".git").is_dir() && made.join("CLAUDE.md").is_file());
        assert_eq!(list.paths(), [made.display().to_string()]);
        let known = list.paths();
        let again = discover(&workspace, &known, Vec::new());
        assert_eq!(
            again.folders.len(),
            1,
            "the new project is not offered again"
        );

        let refused = NewProject::Create {
            name: "../out".into(),
            git: false,
            github: false,
            claude_md: false,
        };
        assert!(add(&list, &workspace, refused).await.is_err());
    }
}
