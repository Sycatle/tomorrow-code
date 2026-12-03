//! The git worktrees of the subagents whose definition or call says `isolation: "worktree"`, as
//! Claude Code 2.1.330 makes them: `agent-<agentId>` under `.claude/worktrees/` of the
//! repository, on the branch `worktree-agent-<agentId>`, from `origin/HEAD` when the repository
//! has it, else from `HEAD`. The [`Worktrees`] service makes and removes them (hooks, base ref,
//! sparse paths, warm pool). At the end of its task, a worktree the agent changed nothing in goes
//! with its branch; one it changed stays, and its report names it.
//!
//! The subagent's Bash commands, its sandbox, its file tools and its permissions work in the
//! worktree (see [`Permissions::enter_worktree`]). Only a repository whose root lies inside the
//! launch directory gets one: the subagent never writes outside the folder the session was
//! launched in. Nothing is read from the worktree: the settings, hooks and instructions stay
//! those of the launch.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use tmrw_sandbox::Worktree;
use tmrw_tools::KeptWorktree;
use tmrw_worktree::{Made, Request, WorktreeSettings, Worktrees};

pub(super) use tmrw_worktree::{WORKTREES, git};

use super::permissions::Permissions;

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
    made: Made,
    session: String,
}

impl AgentWorktree {
    /// Whether the agent changed something: a file, or a commit. When git cannot tell, it did:
    /// nothing is removed that might hold work.
    async fn changed(&self) -> bool {
        let status = git(&self.made.path, &["status", "--porcelain"]).await;
        let commits = match &self.made.base {
            Some(base) => {
                let range = format!("{base}..HEAD");
                git(&self.made.path, &["rev-list", "--count", &range]).await
            }
            None => Ok("0".to_owned()),
        };
        match (status, commits) {
            (Ok(status), Ok(commits)) => !status.is_empty() || commits != "0",
            _ => true,
        }
    }

    /// Removes the worktree and its branch when the agent changed nothing; else keeps both and
    /// says where they are.
    async fn finish(self, worktrees: &Worktrees) -> Option<KeptWorktree> {
        let made = &self.made;
        if self.changed().await {
            let branch = made.branch.clone().unwrap_or_default();
            return Some(KeptWorktree::new(&made.path, &branch));
        }
        let branch = made.branch.as_deref();
        let removed = worktrees
            .remove(&self.session, &made.root, &made.path, branch)
            .await;
        if let Err(error) = removed {
            tracing::warn!(
                "the worktree {} of an agent stays: {error}",
                made.path.display()
            );
        }
        None
    }
}

/// The worktrees of the running subagents, by subagent, until each finishes or ends.
#[derive(Clone)]
pub(crate) struct AgentWorktrees {
    service: Worktrees,
    open: Arc<Mutex<HashMap<String, AgentWorktree>>>,
}

impl Default for AgentWorktrees {
    fn default() -> Self {
        Self::new(Worktrees::new(
            tmrw_hooks::Hooks::default(),
            WorktreeSettings::default(),
        ))
    }
}

impl AgentWorktrees {
    pub(crate) fn new(service: Worktrees) -> Self {
        Self {
            service,
            open: Arc::default(),
        }
    }

    /// Makes a worktree for the subagent `child` of `session` and moves its calls into it.
    pub(crate) async fn open(
        &self,
        child: &str,
        session: &str,
        permissions: &Permissions,
    ) -> Result<(), String> {
        let name = format!("agent-{}", agent_id(child));
        let branch = format!("worktree-{name}");
        let made = self
            .service
            .create(Request {
                owner: child,
                session,
                launch: permissions.launch_dir(),
                name: &name,
                branch: &branch,
                what: "agent worktree",
                pooled: true,
            })
            .await?;
        let git_dir = made
            .git_dir
            .clone()
            .unwrap_or_else(|| made.path.join(".git"));
        let entered = Worktree::new(&made.path, &git_dir)
            .map_err(|error| error.to_string())
            .and_then(|sandboxed| permissions.enter_worktree(child, sandboxed));
        let worktree = AgentWorktree {
            made,
            session: session.to_owned(),
        };
        if let Err(error) = entered {
            worktree.finish(&self.service).await;
            return Err(format!("Cannot create agent worktree: {error}"));
        }
        self.lock().insert(child.to_owned(), worktree);
        Ok(())
    }

    /// The files `child` changed that another agent changed too, new since the last call.
    pub(crate) async fn overlaps(&self, child: &str) -> Vec<tmrw_worktree::Overlap> {
        self.service.overlaps(child).await
    }

    /// Where the subagent `child` works, if it has a worktree.
    pub(crate) fn path_of(&self, child: &str) -> Option<PathBuf> {
        self.lock()
            .get(child)
            .map(|worktree| worktree.made.path.clone())
    }

    /// The subagent `child` finished its task: its worktree goes, or stays when it changed it.
    pub(crate) async fn finish(&self, child: &str) -> Option<KeptWorktree> {
        let worktree = self.lock().remove(child)?;
        worktree.finish(&self.service).await
    }

    /// The run of `child` is over without [`Self::finish`]: it was stopped or failed. Its
    /// worktree goes in the background when it changed nothing.
    pub(crate) fn release(&self, child: &str) {
        let Some(worktree) = self.lock().remove(child) else {
            return;
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                let service = self.service.clone();
                runtime.spawn(async move { worktree.finish(&service).await });
            }
            Err(_) => tracing::warn!(
                "the worktree {} of an agent stays: no runtime to remove it",
                worktree.made.path.display()
            ),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, AgentWorktree>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::PermissionMode;
    use crate::session::Audience;
    use std::path::Path;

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

        worktrees.open(CHILD, "s", &permissions).await.unwrap();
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

        worktrees.open(CHILD, "s", &permissions).await.unwrap();
        let path = worktrees.path_of(CHILD).unwrap();
        std::fs::write(path.join("a.txt"), "changed\n").unwrap();
        assert_eq!(
            worktrees.finish(CHILD).await,
            Some(KeptWorktree::new(&path, branch))
        );
        assert!(path.join("a.txt").is_file());

        let other = "fedcba98-7654-3210-fedc-ba9876543210";
        worktrees.open(other, "s", &permissions).await.unwrap();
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
            .open(CHILD, "s", &permissions)
            .await
            .unwrap_err();
        assert!(
            error.starts_with("Cannot create agent worktree: not in a git repository"),
            "{error}"
        );
        assert!(error.contains("Configure WorktreeCreate and WorktreeRemove hooks"));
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
            .open(CHILD, "s", &permissions)
            .await
            .unwrap_err();
        assert!(error.contains("lies outside the folder"), "{error}");
        assert!(!root.join(".claude").exists());
    }
}
