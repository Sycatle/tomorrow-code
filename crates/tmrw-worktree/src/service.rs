use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tmrw_hooks::{Fire, HookEvent, Hooks};

use crate::git::{git, repository};
use crate::overlap::{Overlap, Overlaps};
use crate::pool::{self, Slot};
use crate::settings::{BaseRef, WorktreeSettings};

/// Where the worktrees are made, under the root of the repository.
pub const WORKTREES: &str = ".claude/worktrees";

/// What a worktree is asked for.
pub struct Request<'a> {
    /// Who works in it: a session id or a subagent id. Overlaps are told to owners.
    pub owner: &'a str,
    /// The session the hooks see.
    pub session: &'a str,
    /// The directory the session was launched in: the repository root must lie in it.
    pub launch: &'a Path,
    /// The name under `.claude/worktrees/`, and what a `WorktreeCreate` hook receives.
    pub name: &'a str,
    pub branch: &'a str,
    /// What the error messages call it: `worktree`, `agent worktree`.
    pub what: &'a str,
    /// May take a place of the warm pool: only for the worktrees nobody names.
    pub pooled: bool,
}

/// A worktree that was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub path: PathBuf,
    /// The root of the main checkout; the launch directory for a worktree a hook made.
    pub root: PathBuf,
    /// `None` when a hook made it out of any git repository.
    pub git_dir: Option<PathBuf>,
    pub branch: Option<String>,
    /// The commit it was made from, to count what was done in it.
    pub base: Option<String>,
    /// It was a hook that made it.
    pub hooked: bool,
}

struct Inner {
    hooks: Hooks,
    settings: WorktreeSettings,
    pool: AtomicUsize,
    overlaps: Overlaps,
}

/// The one service that makes and removes worktrees. Cheap to clone.
#[derive(Clone)]
pub struct Worktrees(Arc<Inner>);

impl Worktrees {
    pub fn new(hooks: Hooks, settings: WorktreeSettings) -> Self {
        let pool = AtomicUsize::new(settings.pool.unwrap_or(0));
        Self(Arc::new(Inner {
            hooks,
            settings,
            pool,
            overlaps: Overlaps::default(),
        }))
    }

    /// The size of the warm pool when `worktree.pool` says `auto`: the engine's concurrency cap.
    pub fn auto_pool(&self, size: usize) {
        if self.0.settings.pool.is_none() {
            self.0.pool.store(size, Ordering::Relaxed);
        }
    }

    /// The pool is off when a `WorktreeCreate` hook makes the worktrees, as in Claude Code.
    fn pool_size(&self) -> usize {
        match self.0.hooks.listens(HookEvent::WorktreeCreate) {
            true => 0,
            false => self.0.pool.load(Ordering::Relaxed),
        }
    }

    /// Makes a worktree: by the `WorktreeCreate` hooks when the settings have some, else by git
    /// in `.claude/worktrees/<name>`, on a new branch from `worktree.baseRef`.
    ///
    /// # Errors
    /// Why it cannot be made, as Claude Code words it.
    pub async fn create(&self, request: Request<'_>) -> Result<Made, String> {
        let what = request.what;
        let made = if self.0.hooks.listens(HookEvent::WorktreeCreate) {
            self.by_hook(&request).await
        } else {
            self.by_git(&request).await
        }
        .map_err(|error| format!("Cannot create {what}: {error}"))?;
        if let Some(base) = &made.base {
            self.0
                .overlaps
                .add(&made.path, request.owner, &made.root, base);
        }
        Ok(made)
    }

    async fn by_hook(&self, request: &Request<'_>) -> Result<Made, String> {
        let fire = Fire::new(HookEvent::WorktreeCreate, request.session)
            .cwd(request.launch)
            .field("name", request.name);
        let outcome = self.0.hooks.fire(fire).await;
        if let Some(reason) = outcome.block_reasons().first() {
            return Err(format!("the WorktreeCreate hook failed: {reason}"));
        }
        let path = outcome
            .worktree_path()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.is_dir())
            .ok_or("the WorktreeCreate hook did not print the path of a directory that exists")?;
        let repository = repository(&path).await;
        Ok(Made {
            path,
            root: request.launch.to_path_buf(),
            git_dir: repository.map(|(_, git_dir)| git_dir),
            branch: None,
            base: None,
            hooked: true,
        })
    }

    async fn by_git(&self, request: &Request<'_>) -> Result<Made, String> {
        let (root, git_dir) = repository(request.launch).await.ok_or(
            "not in a git repository and no WorktreeCreate hooks are configured. Configure \
             WorktreeCreate and WorktreeRemove hooks in settings.json for another version-control \
             system.",
        )?;
        let launch = std::fs::canonicalize(request.launch).map_err(|error| error.to_string())?;
        if !root.starts_with(&launch) {
            return Err(format!(
                "the root of the repository, {}, lies outside the folder this session was \
                 launched in, {}.",
                root.display(),
                launch.display()
            ));
        }
        let base = self.base(&root).await?;
        let taken = match request.pooled {
            true => {
                let size = self.pool_size();
                pool::take(&root, &git_dir, size, request.branch, &base).await?
            }
            false => None,
        };
        let path = match taken {
            Some(path) => path,
            None => {
                let path = root.join(WORKTREES).join(request.name);
                let target = path.to_string_lossy().into_owned();
                let sparse = !self.0.settings.sparse_paths.is_empty();
                let mut add = vec!["worktree", "add", "-b", request.branch];
                if sparse {
                    add.push("--no-checkout");
                }
                add.extend([target.as_str(), base.as_str()]);
                git(&root, &add).await?;
                path
            }
        };
        self.sparse(&path).await?;
        self.link(&root, &path);
        include(&root, &path).await;
        exclude_places(&git_dir);
        Ok(Made {
            path,
            root,
            git_dir: Some(git_dir),
            branch: Some(request.branch.to_owned()),
            base: Some(base),
            hooked: false,
        })
    }

    /// `worktree.symlinkDirectories`: each directory of the main checkout that the worktree does
    /// not have becomes a link to it. A path that leaves the repository is skipped.
    fn link(&self, root: &Path, path: &Path) {
        for dir in &self.0.settings.symlink_directories {
            let relative = Path::new(dir.trim_end_matches('/'));
            let inside = relative
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
            let (source, target) = (root.join(relative), path.join(relative));
            if !inside || !source.is_dir() || target.symlink_metadata().is_ok() {
                continue;
            }
            if let Some(parent) = target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(error) = std::os::unix::fs::symlink(&source, &target) {
                tracing::warn!(dir, %error, "worktree.symlinkDirectories: link not made");
            }
        }
    }

    /// `worktree.sparsePaths`: a cone sparse checkout of those directories, else the whole tree.
    async fn sparse(&self, path: &Path) -> Result<(), String> {
        let paths = &self.0.settings.sparse_paths;
        if paths.is_empty() {
            let _ = git(path, &["sparse-checkout", "disable"]).await;
            return Ok(());
        }
        let mut set = vec!["sparse-checkout", "set", "--cone", "--"];
        set.extend(paths.iter().map(String::as_str));
        git(path, &set).await?;
        git(path, &["reset", "--hard", "-q"]).await.map(drop)
    }

    /// The commit a new worktree starts from.
    async fn base(&self, root: &Path) -> Result<String, String> {
        if self.0.settings.base_ref == BaseRef::Fresh {
            let remote = ["rev-parse", "--verify", "--quiet", "origin/HEAD^{commit}"];
            if let Ok(commit) = git(root, &remote).await
                && !commit.is_empty()
            {
                return Ok(commit);
            }
        }
        git(root, &["rev-parse", "--verify", "HEAD^{commit}"]).await
    }

    /// Removes the worktree at `path`, and its `branch`: by the `WorktreeRemove` hooks when the
    /// settings have some, else back to the pool when it is a place of it, else by git.
    ///
    /// # Errors
    /// What git or the hook said.
    pub async fn remove(
        &self,
        session: &str,
        root: &Path,
        path: &Path,
        branch: Option<&str>,
    ) -> Result<(), String> {
        self.0.overlaps.forget(path);
        if self.0.hooks.listens(HookEvent::WorktreeRemove) {
            let fire = Fire::new(HookEvent::WorktreeRemove, session)
                .cwd(root)
                .field("worktree_path", path.display().to_string());
            let outcome = self.0.hooks.fire(fire).await;
            return match outcome.block_reasons().first() {
                Some(reason) => Err(format!("the WorktreeRemove hook failed: {reason}")),
                None => Ok(()),
            };
        }
        let git_dir = repository(root).await.map(|(_, git_dir)| git_dir);
        let pooled = match &git_dir {
            Some(git_dir) => pool::give_back(root, git_dir, path).await,
            None => false,
        };
        if !pooled {
            let target = path.to_string_lossy().into_owned();
            git(root, &["worktree", "remove", "--force", &target]).await?;
        }
        if let Some(branch) = branch {
            let _ = git(root, &["branch", "-D", branch]).await;
        }
        Ok(())
    }

    /// The files the owner changed that another agent of the repository changed too, new since the
    /// last call: the notification to send to both, once per file and per pair.
    pub async fn overlaps(&self, owner: &str) -> Vec<Overlap> {
        self.0.overlaps.new_for(owner).await
    }

    /// The places of the warm pool of the repository at `root`.
    pub async fn slots(&self, root: &Path) -> Vec<Slot> {
        match repository(root).await {
            Some((root, git_dir)) => {
                pool::slots(&root, &git_dir, self.0.pool.load(Ordering::Relaxed)).await
            }
            None => Vec::new(),
        }
    }

    /// `CleanWorktrees`: when the pool weighs more than `worktree.poolDiskGb`, the ignored files
    /// of its free places go. Returns how many places were purged.
    pub async fn clean(&self, root: &Path) -> usize {
        let Some((root, git_dir)) = repository(root).await else {
            return 0;
        };
        let limit = self.0.settings.pool_disk_gb.saturating_mul(1 << 30);
        let size = self.0.pool.load(Ordering::Relaxed);
        pool::purge(&root, &git_dir, size, limit).await
    }
}

/// `.worktreeinclude` at the root of the main checkout (`.gitignore` syntax): the files it matches
/// that git ignores are copied into the new worktree, so a `.env` follows. Tracked files never
/// are; one the worktree already has stays.
async fn include(root: &Path, path: &Path) {
    let list = root.join(".worktreeinclude");
    if !list.is_file() {
        return;
    }
    let from = format!("--exclude-from={}", list.display());
    let Ok(matched) = git(root, &["ls-files", "-z", "--others", "--ignored", &from]).await else {
        return;
    };
    let candidates: Vec<&str> = matched
        .split('\0')
        .filter(|file| !file.is_empty() && !file.starts_with(".claude/worktrees/"))
        .collect();
    for chunk in candidates.chunks(256) {
        let mut args = vec!["check-ignore", "--"];
        args.extend(chunk);
        // Exit 1 when none is ignored.
        let ignored = git(root, &args).await.unwrap_or_default();
        for file in ignored.lines().filter(|file| !file.is_empty()) {
            let target = path.join(file);
            if target.symlink_metadata().is_ok() {
                continue;
            }
            if let Some(parent) = target.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(error) = std::fs::copy(root.join(file), &target) {
                tracing::warn!(file, %error, ".worktreeinclude: file not copied");
            }
        }
    }
}

/// Leaves the places of the worktrees out of the person's `git status`: `/.claude/worktrees/` in
/// the `info/exclude` of the repository, written once.
fn exclude_places(git_dir: &Path) {
    let line = format!("/{WORKTREES}/");
    let file = git_dir.join("info/exclude");
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    if text.lines().any(|known| known.trim() == line) {
        return;
    }
    let _ = std::fs::create_dir_all(git_dir.join("info"));
    let separator = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    if let Err(error) = std::fs::write(&file, format!("{text}{separator}{line}\n")) {
        tracing::warn!(%error, "info/exclude: the worktrees stay visible to git status");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_places_are_excluded_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("info")).unwrap();
        std::fs::write(dir.path().join("info/exclude"), "# git ls-files\n*.log").unwrap();
        exclude_places(dir.path());
        exclude_places(dir.path());
        let text = std::fs::read_to_string(dir.path().join("info/exclude")).unwrap();
        assert_eq!(text, "# git ls-files\n*.log\n/.claude/worktrees/\n");
    }
}
