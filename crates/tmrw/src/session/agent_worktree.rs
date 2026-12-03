//! The git worktrees of the subagents whose definition or call says `isolation: "worktree"`, as
//! Claude Code 2.1.330 makes them: `agent-<agentId>` under `.claude/worktrees/` of the
//! repository, on the branch `worktree-agent-<agentId>`, from `origin/HEAD` when the repository
//! has it, else from `HEAD`. At the end of its task, a worktree the agent changed nothing in goes
//! with its branch; one it changed stays, and its report names it.
//!
//! The subagent's Bash commands, its sandbox, its file tools and its permissions work in the
//! worktree (see [`Permissions::enter_worktree`]). Only a repository whose root lies inside the
//! launch directory gets one: the subagent never writes outside the folder the session was
//! launched in. Nothing is read from the worktree: the settings, hooks and instructions stay
//! those of the launch.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tmrw_sandbox::Worktree;
use tmrw_tools::KeptWorktree;

use super::permissions::Permissions;

/// Where the worktrees are made, under the root of the repository.
pub(super) const WORKTREES: &str = ".claude/worktrees";

const NOT_IN_A_REPOSITORY: &str = "Cannot create agent worktree: not in a git repository and no \
WorktreeCreate hooks are configured. Configure WorktreeCreate/WorktreeRemove hooks in \
settings.json to use worktree isolation with other VCS systems.";

/// Runs git in `dir`; its stdout, trimmed, or its stderr as the error.
pub(super) async fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("cannot run git: {error}"))?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned()),
        false => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    }
}

/// The root of the main checkout of the repository that holds `dir`, and its git directory, both
/// free of symbolic links; `None` out of a repository with a working tree.
pub(super) async fn repository(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let common = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await
    .ok()?;
    let git_dir = std::fs::canonicalize(common).ok()?;
    let root = git_dir
        .parent()
        .filter(|_| git_dir.file_name().is_some_and(|name| name == ".git"))?
        .to_path_buf();
    Some((root, git_dir))
}

/// The commit a new worktree starts from: the default branch of `origin` when the repository has
/// one, else the local `HEAD`.
pub(super) async fn base(root: &Path) -> Result<String, String> {
    let remote = ["rev-parse", "--verify", "--quiet", "origin/HEAD^{commit}"];
    match git(root, &remote).await {
        Ok(commit) if !commit.is_empty() => Ok(commit),
        _ => git(root, &["rev-parse", "--verify", "HEAD^{commit}"]).await,
    }
}

/// Claude Code's id of an agent, `a` and 16 hexadecimal digits, taken from the id of its session.
fn agent_id(child: &str) -> String {
    let hex = child
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|digit| digit.to_ascii_lowercase())
        .chain(std::iter::repeat('0'))
        .take(16)
        .collect::<String>();
    format!("a{hex}")
}

/// The worktree of one subagent.
#[derive(Debug)]
struct AgentWorktree {
    /// The root of the main checkout, where git runs to remove it.
    root: PathBuf,
    git_dir: PathBuf,
    path: PathBuf,
    branch: String,
    /// The commit it was made from, to count the commits made in it.
    base: String,
}

impl AgentWorktree {
    /// A new worktree for the subagent `child` of the repository whose root is `launch` or lies
    /// in it.
    async fn create(launch: &Path, child: &str) -> Result<Self, String> {
        let (root, git_dir) = repository(launch)
            .await
            .ok_or_else(|| NOT_IN_A_REPOSITORY.to_owned())?;
        let launch = std::fs::canonicalize(launch).map_err(|error| error.to_string())?;
        if !root.starts_with(&launch) {
            return Err(format!(
                "Cannot create agent worktree: the root of the repository, {}, lies outside the \
                 folder this session was launched in, {}.",
                root.display(),
                launch.display()
            ));
        }
        let name = format!("agent-{}", agent_id(child));
        let branch = format!("worktree-{name}");
        let path = root.join(WORKTREES).join(&name);
        let base = base(&root)
            .await
            .map_err(|error| format!("Cannot create agent worktree: {error}"))?;
        let target = path.to_string_lossy().into_owned();
        git(&root, &["worktree", "add", "-b", &branch, &target, &base])
            .await
            .map_err(|error| format!("Cannot create agent worktree: {error}"))?;
        Ok(Self {
            root,
            git_dir,
            path,
            branch,
            base,
        })
    }

    /// Whether the agent changed something: a file, or a commit. When git cannot tell, it did:
    /// nothing is removed that might hold work.
    async fn changed(&self) -> bool {
        let status = git(&self.path, &["status", "--porcelain"]).await;
        let range = format!("{}..HEAD", self.base);
        let commits = git(&self.path, &["rev-list", "--count", &range]).await;
        match (status, commits) {
            (Ok(status), Ok(commits)) => !status.is_empty() || commits != "0",
            _ => true,
        }
    }

    /// Removes the worktree and its branch when the agent changed nothing; else keeps both and
    /// says where they are.
    async fn finish(self) -> Option<KeptWorktree> {
        if self.changed().await {
            return Some(KeptWorktree::new(&self.path, &self.branch));
        }
        let path = self.path.to_string_lossy().into_owned();
        let removed = git(&self.root, &["worktree", "remove", "--force", &path]).await;
        if let Err(error) = removed.and(git(&self.root, &["branch", "-D", &self.branch]).await) {
            tracing::warn!("the worktree {path} of an agent stays: {error}");
        }
        None
    }
}

/// The worktrees of the running subagents, by subagent, until each finishes or ends.
#[derive(Clone, Default)]
pub(crate) struct AgentWorktrees(Arc<Mutex<HashMap<String, AgentWorktree>>>);

impl AgentWorktrees {
    /// Makes a worktree for the subagent `child` and moves its calls into it.
    pub(crate) async fn open(&self, child: &str, permissions: &Permissions) -> Result<(), String> {
        let worktree = AgentWorktree::create(permissions.launch_dir(), child).await?;
        let entered = Worktree::new(&worktree.path, &worktree.git_dir)
            .map_err(|error| error.to_string())
            .and_then(|sandboxed| permissions.enter_worktree(child, sandboxed));
        if let Err(error) = entered {
            worktree.finish().await;
            return Err(format!("Cannot create agent worktree: {error}"));
        }
        self.lock().insert(child.to_owned(), worktree);
        Ok(())
    }

    /// Where the subagent `child` works, if it has a worktree.
    pub(crate) fn path_of(&self, child: &str) -> Option<PathBuf> {
        self.lock().get(child).map(|worktree| worktree.path.clone())
    }

    /// The subagent `child` finished its task: its worktree goes, or stays when it changed it.
    pub(crate) async fn finish(&self, child: &str) -> Option<KeptWorktree> {
        let worktree = self.lock().remove(child)?;
        worktree.finish().await
    }

    /// The run of `child` is over without [`Self::finish`]: it was stopped or failed. Its
    /// worktree goes in the background when it changed nothing.
    pub(crate) fn release(&self, child: &str) {
        let Some(worktree) = self.lock().remove(child) else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(worktree.finish());
            }
            Err(_) => tracing::warn!(
                "the worktree {} of an agent stays: no runtime to remove it",
                worktree.path.display()
            ),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, AgentWorktree>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::PermissionMode;
    use crate::session::Audience;

    const CHILD: &str = "0123abcd-4567-89ef-0123-456789abcdef";

    /// Runs git in `dir` with an identity of its own and no signing, as a test needs.
    fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    /// A repository with one commit, and the permissions of a session launched at its root.
    fn repository() -> (tempfile::TempDir, PathBuf, Permissions) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        run_git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        run_git(&root, &["add", "a.txt"]);
        run_git(&root, &["commit", "-q", "-m", "a"]);
        let permissions = Permissions::bare(&root, PermissionMode::Default, Audience::Headless);
        (dir, root, permissions)
    }

    fn branches(root: &Path) -> String {
        run_git(root, &["branch", "--list", "worktree-*"])
    }

    #[test]
    fn the_agent_id_is_claude_code_s() {
        assert_eq!(agent_id(CHILD), "a0123abcd456789ef");
        assert_eq!(agent_id("ab"), "aab00000000000000");
    }

    #[tokio::test]
    async fn an_unchanged_worktree_goes_with_its_branch() {
        let (_dir, root, permissions) = repository();
        let worktrees = AgentWorktrees::default();

        worktrees.open(CHILD, &permissions).await.unwrap();
        let path = worktrees.path_of(CHILD).unwrap();
        assert_eq!(path, root.join(".claude/worktrees/agent-a0123abcd456789ef"));
        assert!(path.join("a.txt").is_file());
        assert_eq!(
            run_git(&path, &["branch", "--show-current"]),
            "worktree-agent-a0123abcd456789ef"
        );
        assert_eq!(permissions.current_dir(CHILD), path);
        assert_eq!(permissions.current_dir("other"), root);

        assert_eq!(worktrees.finish(CHILD).await, None);
        assert!(!path.exists());
        assert_eq!(branches(&root), "");
        assert_eq!(worktrees.path_of(CHILD), None);
        permissions.leave_worktree(CHILD);
        assert_eq!(permissions.current_dir(CHILD), root);
    }

    #[tokio::test]
    async fn a_worktree_with_a_changed_file_or_a_commit_stays_with_its_branch() {
        let (_dir, root, permissions) = repository();
        let worktrees = AgentWorktrees::default();
        let branch = "worktree-agent-a0123abcd456789ef";

        worktrees.open(CHILD, &permissions).await.unwrap();
        let path = worktrees.path_of(CHILD).unwrap();
        std::fs::write(path.join("a.txt"), "changed\n").unwrap();
        assert_eq!(
            worktrees.finish(CHILD).await,
            Some(KeptWorktree::new(&path, branch))
        );
        assert!(path.join("a.txt").is_file());

        let other = "fedcba98-7654-3210-fedc-ba9876543210";
        worktrees.open(other, &permissions).await.unwrap();
        let committed = worktrees.path_of(other).unwrap();
        std::fs::write(committed.join("b.txt"), "b\n").unwrap();
        run_git(&committed, &["add", "b.txt"]);
        run_git(&committed, &["commit", "-q", "-m", "b"]);
        assert!(worktrees.finish(other).await.is_some());
        assert!(committed.exists());
        assert_eq!(branches(&root).lines().count(), 2);
    }

    #[tokio::test]
    async fn out_of_a_repository_no_worktree_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let permissions =
            Permissions::bare(dir.path(), PermissionMode::Default, Audience::Headless);
        let error = AgentWorktrees::default()
            .open(CHILD, &permissions)
            .await
            .unwrap_err();
        assert_eq!(error, NOT_IN_A_REPOSITORY);
        assert!(!dir.path().join(".claude").exists());
    }

    #[tokio::test]
    async fn a_repository_whose_root_is_above_the_launch_directory_gets_none() {
        let (_dir, root, _) = repository();
        std::fs::create_dir(root.join("sub")).unwrap();
        let permissions = Permissions::bare(
            &root.join("sub"),
            PermissionMode::Default,
            Audience::Headless,
        );
        let error = AgentWorktrees::default()
            .open(CHILD, &permissions)
            .await
            .unwrap_err();
        assert!(error.contains("lies outside the folder"), "{error}");
        assert!(!root.join(".claude").exists());
    }
}
