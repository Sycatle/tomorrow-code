//! Two agents that work in worktrees of one repository and change the same file: each is told,
//! once per file and per pair. `git merge-tree` and the merge queue decide a real conflict.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::git::git;

/// A file that two agents changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlap {
    pub file: String,
    /// The agent whose turn ended.
    pub first: String,
    /// The one already working on it.
    pub second: String,
}

struct Active {
    owner: String,
    root: PathBuf,
    base: String,
}

/// The worktrees in use and the overlaps already told.
#[derive(Default)]
pub(crate) struct Overlaps {
    active: Mutex<HashMap<PathBuf, Active>>,
    told: Mutex<HashSet<(String, String, String)>>,
}

impl Overlaps {
    pub(crate) fn add(&self, path: &Path, owner: &str, root: &Path, base: &str) {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                path.to_path_buf(),
                Active {
                    owner: owner.to_owned(),
                    root: root.to_path_buf(),
                    base: base.to_owned(),
                },
            );
    }

    pub(crate) fn forget(&self, path: &Path) {
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(gone) = active.remove(path) {
            self.told
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(_, a, b)| *a != gone.owner && *b != gone.owner);
        }
    }

    /// The files `owner` changed since its base that another active worktree of the repository
    /// changed too, and that were not told yet.
    pub(crate) async fn new_for(&self, owner: &str) -> Vec<Overlap> {
        let (mine, others) = {
            let active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            let Some((path, mine)) = active.iter().find(|(_, it)| it.owner == owner) else {
                return Vec::new();
            };
            let others = active
                .iter()
                .filter(|(_, it)| it.root == mine.root && it.owner != owner)
                .map(|(path, it)| (path.clone(), it.owner.clone(), it.base.clone()))
                .collect::<Vec<_>>();
            ((path.clone(), mine.base.clone()), others)
        };
        let ours = changed(&mine.0, &mine.1).await;
        if ours.is_empty() {
            return Vec::new();
        }
        let mut found = Vec::new();
        for (path, other, base) in others {
            for file in changed(&path, &base).await.intersection(&ours) {
                let (low, high) = if owner < other.as_str() {
                    (owner.to_owned(), other.clone())
                } else {
                    (other.clone(), owner.to_owned())
                };
                let new = self
                    .told
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert((file.clone(), low, high));
                if new {
                    found.push(Overlap {
                        file: file.clone(),
                        first: owner.to_owned(),
                        second: other.clone(),
                    });
                }
            }
        }
        found.sort_by(|a, b| a.file.cmp(&b.file));
        found
    }
}

/// The files changed in `path` since `base`, written by Bash or not, committed or not.
async fn changed(path: &Path, base: &str) -> HashSet<String> {
    let diff = git(path, &["diff", "--name-only", base]).await;
    let new = git(path, &["ls-files", "--others", "--exclude-standard"]).await;
    [diff, new]
        .into_iter()
        .filter_map(Result::ok)
        .flat_map(|names| names.lines().map(str::to_owned).collect::<Vec<_>>())
        .filter(|name| !name.is_empty())
        .collect()
}
