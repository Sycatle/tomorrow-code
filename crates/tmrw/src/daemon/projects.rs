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
            color: group.settings().color,
            budget_cents: group.settings().budget_cents,
            slots: group.settings().slots,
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

/// What the folder holds that tmrw uses, as the page reads it.
fn detect(folder: &Path) -> Vec<Detection> {
    crate::projects::detect(folder)
        .into_iter()
        .map(|line| Detection {
            ok: line.ok,
            text: line.text,
        })
        .collect()
}

/// `owner/repo` of the first GitHub remote of `.git/config`.
pub(super) fn github_remote(folder: &Path) -> Option<String> {
    crate::projects::github_remote(folder)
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

/// The repositories of the GitHub org of `group` not cloned yet; none when it has no org or
/// without `gh`.
pub(super) async fn org_repos(list: &ProjectList, group: &str) -> Vec<String> {
    let file = list.file.clone();
    let group = group.to_owned();
    tokio::task::spawn_blocking(move || {
        crate::projects::Creator::new(&file, &crate::projects::System)
            .org_repos(&group)
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default()
}

/// `AddProject`: registers a folder, creates one in the workspace or the folder of its group, or
/// clones a repository there, through the registry; the folder of the project.
pub(super) async fn add(list: &ProjectList, source: NewProject) -> Result<PathBuf, String> {
    add_with(list, source, std::sync::Arc::new(crate::projects::System)).await
}

async fn add_with(
    list: &ProjectList,
    source: NewProject,
    runner: std::sync::Arc<dyn crate::projects::Runner>,
) -> Result<PathBuf, String> {
    let file = list.file.clone();
    let made = tokio::task::spawn_blocking(move || {
        let creator = crate::projects::Creator::new(&file, runner.as_ref());
        match source {
            NewProject::Open { path, group } => {
                creator.add(&file.folders().expand(&path), group.as_deref())
            }
            NewProject::Create {
                name,
                git,
                github,
                claude_md,
                group,
            } => {
                let github = if github {
                    crate::projects::GitHub::OfGroup
                } else {
                    crate::projects::GitHub::Off
                };
                creator.create(&name, group.as_deref(), git, github, claude_md)
            }
            NewProject::Clone { repo, group } => creator.clone(&repo, group.as_deref()),
        }
    })
    .await
    .map_err(|error| error.to_string())??;
    Ok(made.1)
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
        let folders = crate::projects::Folders::new(
            workspace.clone(),
            Some(dir.path().to_path_buf()),
            Vec::new(),
        );
        let list = ProjectList::with(dir.path(), folders);

        let found = discover(&workspace, &[], Vec::new());
        assert_eq!(found.folders.len(), 1);
        let texts: Vec<&str> = found.folders[0]
            .detected
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(texts[..2], ["git · branch dev", "GitHub: me/old"]);

        let fake = std::sync::Arc::new(crate::projects::create::tests::Fake::default());
        let made = add_with(
            &list,
            NewProject::Create {
                name: "neuf".into(),
                git: true,
                github: false,
                claude_md: true,
                group: None,
            },
            fake.clone(),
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
            group: None,
        };
        assert!(
            add_with(&list, refused.clone(), fake.clone())
                .await
                .is_err()
        );
        let home = NewProject::Open {
            path: "~/Workspace/old".into(),
            group: None,
        };
        let opened = add_with(&list, home, fake).await.unwrap();
        assert_eq!(opened, workspace.join("old"), "~ is the home");
    }
}
