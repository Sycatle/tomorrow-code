//! The warm pool: `pool-<n>` places under `.claude/worktrees/`, which stay between two branches.
//! A place is taken with `git switch -f -C <branch> <base>` and `git clean -fd`, so tracked and
//! untracked files are gone but the ignored ones (`target`, `node_modules`) stay warm.

use std::path::{Path, PathBuf};

use crate::git::git;
use crate::service::WORKTREES;

/// One place of the pool, for the Système page and `tmrw doctor`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub path: PathBuf,
    pub taken: bool,
    /// What the place weighs on disk, warm files included.
    pub bytes: u64,
}

fn place(root: &Path, number: usize) -> PathBuf {
    root.join(WORKTREES).join(format!("pool-{number}"))
}

/// The number of a place from its path, if it is one of the pool's.
fn number(root: &Path, path: &Path) -> Option<usize> {
    let name = path.strip_prefix(root.join(WORKTREES)).ok()?;
    name.to_str()?.strip_prefix("pool-")?.parse().ok()
}

fn marker(git_dir: &Path, number: usize) -> PathBuf {
    git_dir.join("tmrw-pool").join(number.to_string())
}

/// Whether a process still lives, by `/proc`.
fn alive(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

/// A place is taken while its marker holds the pid of a live process.
fn taken(marker: &Path) -> bool {
    std::fs::read_to_string(marker)
        .ok()
        .and_then(|pid| pid.trim().parse().ok())
        .is_some_and(alive)
}

fn claim(marker: &Path) -> bool {
    use std::io::Write;
    if let Some(dir) = marker.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    for _ in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(marker)
        {
            Ok(mut file) => return write!(file, "{}", std::process::id()).is_ok(),
            Err(_) if taken(marker) => return false,
            Err(_) => {
                let _ = std::fs::remove_file(marker);
            }
        }
    }
    false
}

/// Takes a free place of `size` on `branch`, from `base`; `None` when all are taken.
pub(crate) async fn take(
    root: &Path,
    git_dir: &Path,
    size: usize,
    branch: &str,
    base: &str,
) -> Result<Option<PathBuf>, String> {
    for number in 1..=size {
        let marker = marker(git_dir, number);
        if !claim(&marker) {
            continue;
        }
        let path = place(root, number);
        return match prepare(root, &path, branch, base).await {
            Ok(()) => Ok(Some(path)),
            Err(error) => {
                let _ = std::fs::remove_file(&marker);
                Err(error)
            }
        };
    }
    Ok(None)
}

async fn prepare(root: &Path, path: &Path, branch: &str, base: &str) -> Result<(), String> {
    if !path.join(".git").exists() {
        let target = path.to_string_lossy().into_owned();
        git(root, &["worktree", "add", "--detach", &target, base]).await?;
    }
    git(path, &["switch", "-f", "-C", branch, base]).await?;
    git(path, &["clean", "-fdq"]).await.map(drop)
}

/// Gives the place at `path` back, off its branch and clean; false when it is not the pool's.
pub(crate) async fn give_back(root: &Path, git_dir: &Path, path: &Path) -> bool {
    let Some(number) = number(root, path) else {
        return false;
    };
    let left = git(path, &["switch", "-f", "--detach", "HEAD"]).await;
    let clean = git(path, &["clean", "-fdq"]).await;
    if let Err(error) = left.and(clean) {
        tracing::warn!("the pool place {} stays taken: {error}", path.display());
        return true;
    }
    let _ = std::fs::remove_file(marker(git_dir, number));
    true
}

/// What each of the `size` places is.
pub(crate) async fn slots(root: &Path, git_dir: &Path, size: usize) -> Vec<Slot> {
    let mut found = Vec::new();
    for number in 1..=size {
        let path = place(root, number);
        if !path.join(".git").exists() {
            continue;
        }
        let bytes = {
            let path = path.clone();
            tokio::task::spawn_blocking(move || weight(&path))
                .await
                .unwrap_or(0)
        };
        found.push(Slot {
            taken: taken(&marker(git_dir, number)),
            path,
            bytes,
        });
    }
    found
}

/// Deletes the ignored files of the free places when the pool weighs more than `limit` bytes.
/// Returns how many places were purged.
pub(crate) async fn purge(root: &Path, git_dir: &Path, size: usize, limit: u64) -> usize {
    let all = slots(root, git_dir, size).await;
    if all.iter().map(|slot| slot.bytes).sum::<u64>() <= limit {
        return 0;
    }
    let mut purged = 0;
    for slot in all.iter().filter(|slot| !slot.taken) {
        match git(&slot.path, &["clean", "-fdxq"]).await {
            Ok(_) => purged += 1,
            Err(error) => tracing::warn!("cannot purge {}: {error}", slot.path.display()),
        }
    }
    purged
}

fn weight(path: &Path) -> u64 {
    let mut total = 0;
    let mut pending = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => {
                    total += entry.metadata().map_or(0, |meta| meta.len());
                }
                _ => {}
            }
        }
    }
    total
}
