//! The projects the person adds from the web (`GET /api/discover`, `AddProject`): what the
//! workspace folder holds, and the list of added projects the daemon keeps beside its journal,
//! which the page shows even before a session ran there.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tmrw_web_types::{Detection, Discovery, FoundFolder, NewProject};

/// The most folders the dialog offers.
const FOLDERS: usize = 30;
/// How long `gh` may take to list the repositories.
const GH_WAIT: Duration = Duration::from_secs(15);

/// The projects added by hand, in `projects.json` of the daemon's folder.
pub(super) struct ProjectList {
    file: PathBuf,
}

impl ProjectList {
    pub(super) fn new(data: &Path) -> Self {
        Self {
            file: data.join("projects.json"),
        }
    }

    /// The folders added, in the order they were.
    pub(super) fn paths(&self) -> Vec<String> {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn add(&self, path: &Path) -> Result<(), String> {
        let mut paths = self.paths();
        let path = path.display().to_string();
        if !paths.contains(&path) {
            paths.push(path);
        }
        let text = serde_json::to_string_pretty(&paths).map_err(|error| error.to_string())?;
        std::fs::write(&self.file, text).map_err(|error| error.to_string())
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
                .unwrap_or("HEAD détachée")
                .to_owned();
            found.push(line(true, format!("git · branche {branch}")));
            match github_remote(folder) {
                Some(repo) => found.push(line(true, format!("GitHub : {repo}"))),
                None => found.push(line(false, "pas de dépôt GitHub".to_owned())),
            }
        }
        Err(_) => found.push(line(
            false,
            "pas de git : tmrw peut l'initialiser".to_owned(),
        )),
    }
    if folder.join(".claude").is_dir() {
        found.push(line(true, ".claude/".to_owned()));
    } else {
        found.push(line(false, "pas de .claude/".to_owned()));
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
        let list = ProjectList::new(dir.path());

        let found = discover(&workspace, &[], Vec::new());
        assert_eq!(found.folders.len(), 1);
        let texts: Vec<&str> = found.folders[0]
            .detected
            .iter()
            .map(|line| line.text.as_str())
            .collect();
        assert_eq!(texts[..2], ["git · branche dev", "GitHub : me/old"]);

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
