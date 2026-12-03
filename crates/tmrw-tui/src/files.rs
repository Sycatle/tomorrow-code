//! The files of the project, for `@`. A background thread walks the tree, honouring `.gitignore`,
//! and hands its findings over in batches: the list can be searched from the first batch on, and
//! the screen never waits for the walk.
//!
//! The paths live in two arenas (the paths, and the same lowercased), so that a list of a hundred
//! thousand files is a handful of allocations and a keystroke is one pass over a contiguous
//! string.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ignore::WalkBuilder;

use crate::fuzzy::{self, Query};

/// Paths the walk finds before it takes the lock to hand them over.
const BATCH: usize = 1_024;

/// The paths found so far, as two arenas with the end of each path in them.
#[derive(Debug, Default)]
struct Entries {
    text: String,
    ends: Vec<u32>,
    lower: String,
    lower_ends: Vec<u32>,
    /// A walk is running.
    walking: bool,
}

impl Entries {
    fn push(&mut self, path: &str) {
        self.text.push_str(path);
        self.ends.push(self.text.len() as u32);
        self.lower.push_str(&fuzzy::lower(path));
        self.lower_ends.push(self.lower.len() as u32);
    }

    fn len(&self) -> usize {
        self.ends.len()
    }

    fn path(&self, index: usize) -> &str {
        slice(&self.text, &self.ends, index)
    }

    fn lower(&self, index: usize) -> &str {
        slice(&self.lower, &self.lower_ends, index)
    }
}

fn slice<'a>(arena: &'a str, ends: &[u32], index: usize) -> &'a str {
    let start = index
        .checked_sub(1)
        .map_or(0, |before| ends[before] as usize);
    &arena[start..ends[index] as usize]
}

#[derive(Debug)]
struct Shared {
    entries: Mutex<Entries>,
    /// The index is gone: the walk stops.
    stop: AtomicBool,
}

impl Shared {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The files under a root, kept up to date by a walk in the background.
#[derive(Debug)]
pub struct FileIndex {
    root: PathBuf,
    shared: Arc<Shared>,
}

impl FileIndex {
    /// Starts walking `root`. The paths come relative to it.
    pub fn start(root: impl Into<PathBuf>) -> Self {
        let index = Self::empty(root.into());
        index.walk(false);
        index
    }

    /// Walks the tree again, after the files may have changed. What the list holds stays
    /// searchable meanwhile and is replaced when the walk ends. Nothing happens while a walk runs.
    pub fn rescan(&self) {
        self.walk(true);
    }

    /// An index over `paths` and no walk.
    #[cfg(test)]
    pub(crate) fn from_paths<I, S>(paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let index = Self::empty(PathBuf::from("."));
        {
            let mut entries = index.shared.entries();
            for path in paths {
                entries.push(path.as_ref());
            }
        }
        index
    }

    fn empty(root: PathBuf) -> Self {
        Self {
            root,
            shared: Arc::new(Shared {
                entries: Mutex::default(),
                stop: AtomicBool::new(false),
            }),
        }
    }

    /// How many files the walk found so far.
    pub fn len(&self) -> usize {
        self.shared.entries().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The walk is still running: the list may grow.
    pub fn is_walking(&self) -> bool {
        self.shared.entries().walking
    }

    /// The `limit` paths that match `query` best: by score, then the shorter, then by name. With
    /// an empty query, the shortest paths.
    /// How big the file at `path`, relative to the root, is: `12 KB`; `None` for a folder or a
    /// file that cannot be read.
    pub(crate) fn size(&self, path: &str) -> Option<String> {
        let meta = std::fs::metadata(self.root.join(path)).ok()?;
        meta.is_file().then(|| human_size(meta.len()))
    }

    pub(crate) fn matching(&self, query: &Query, limit: usize) -> Vec<String> {
        let entries = self.shared.entries();
        let mut hits: Vec<(i32, usize)> = (0..entries.len())
            .filter_map(|at| query.score(entries.lower(at)).map(|score| (score, at)))
            .collect();
        let order = |a: &(i32, usize), b: &(i32, usize)| {
            b.0.cmp(&a.0)
                .then_with(|| entries.path(a.1).len().cmp(&entries.path(b.1).len()))
                .then_with(|| entries.path(a.1).cmp(entries.path(b.1)))
        };
        if hits.len() > limit {
            hits.select_nth_unstable_by(limit, order);
            hits.truncate(limit);
        }
        hits.sort_unstable_by(order);
        hits.into_iter()
            .map(|(_, at)| entries.path(at).to_owned())
            .collect()
    }

    /// Starts a walk. A `replace` walk gathers its findings aside and swaps them in at the end.
    fn walk(&self, replace: bool) {
        {
            let mut entries = self.shared.entries();
            if entries.walking {
                return;
            }
            entries.walking = true;
        }
        let shared = self.shared.clone();
        let root = self.root.clone();
        let spawned = std::thread::Builder::new()
            .name("tmrw-files".into())
            .spawn({
                let shared = shared.clone();
                move || walk(&root, &shared, replace)
            });
        if spawned.is_err() {
            shared.entries().walking = false;
        }
    }
}

impl Drop for FileIndex {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn walk(root: &Path, shared: &Shared, replace: bool) {
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build();
    let mut aside = Entries::default();
    let mut batch: Vec<String> = Vec::with_capacity(BATCH);
    let hand_over = |batch: &mut Vec<String>, aside: &mut Entries| {
        if replace {
            batch.drain(..).for_each(|path| aside.push(&path));
        } else {
            let mut entries = shared.entries();
            batch.drain(..).for_each(|path| entries.push(&path));
        }
    };
    for entry in walker {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Some(path) = entry
            .path()
            .strip_prefix(root)
            .ok()
            .and_then(|path| path.to_str())
        else {
            continue;
        };
        batch.push(path.to_owned());
        if batch.len() >= BATCH {
            hand_over(&mut batch, &mut aside);
        }
    }
    hand_over(&mut batch, &mut aside);
    let mut entries = shared.entries();
    if replace {
        *entries = aside;
    }
    entries.walking = false;
}

/// `512 B`, `12 KB`, `3.4 MB`.
fn human_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    match bytes {
        0..KB => format!("{bytes} B"),
        KB..MB => format!("{} KB", bytes.div_ceil(KB)),
        _ => format!("{:.1} MB", bytes as f64 / MB as f64),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{Duration, Instant};

    use super::*;

    fn matching(index: &FileIndex, query: &str, limit: usize) -> Vec<String> {
        index.matching(&Query::new(query), limit)
    }

    fn wait(index: &FileIndex) {
        let started = Instant::now();
        while index.is_walking() {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the walk hangs"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_best_matches_come_first_and_the_limit_cuts() {
        let index = FileIndex::from_paths([
            "docs/domain.md",
            "src/main.rs",
            "crates/x/src/main.rs",
            "main.rs",
            "README.md",
        ]);

        assert_eq!(
            matching(&index, "main", 10),
            [
                "main.rs",
                "src/main.rs",
                "crates/x/src/main.rs",
                "docs/domain.md"
            ]
        );
        assert_eq!(matching(&index, "main", 2), ["main.rs", "src/main.rs"]);
        assert_eq!(matching(&index, "readme", 5), ["README.md"]);
        assert!(matching(&index, "zzz", 5).is_empty());
        assert_eq!(
            matching(&index, "", 2),
            ["main.rs", "README.md"],
            "no query: the shortest"
        );
    }

    #[test]
    fn the_walk_lists_the_files_but_not_what_gitignore_hides_nor_git() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::write(root.join(".gitignore"), "target/\n*.log\n").unwrap();
        fs::write(root.join("src/lib.rs"), "").unwrap();
        fs::write(root.join("target/debug/out"), "").unwrap();
        fs::write(root.join(".git/HEAD"), "").unwrap();
        fs::write(root.join("run.log"), "").unwrap();
        fs::write(root.join(".env.example"), "").unwrap();

        let index = FileIndex::start(root);
        wait(&index);

        let mut all = matching(&index, "", 100);
        all.sort();
        assert_eq!(all, [".env.example", ".gitignore", "src/lib.rs"]);
    }

    #[test]
    fn a_rescan_picks_up_the_files_made_since() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "").unwrap();
        let index = FileIndex::start(dir.path());
        wait(&index);
        assert_eq!(index.len(), 1);

        fs::write(dir.path().join("b.txt"), "").unwrap();
        index.rescan();
        wait(&index);

        assert_eq!(matching(&index, "b.t", 5), ["b.txt"]);
        assert_eq!(index.len(), 2);
    }

    /// A tree the size of a large monorepo, as paths: the filter must answer between two
    /// keystrokes. A release build answers in a few milliseconds; a debug build, which runs the
    /// matcher unoptimized, gets ten times the budget.
    #[test]
    fn filtering_a_hundred_thousand_files_stays_within_the_keystroke_budget() {
        let budget = if cfg!(debug_assertions) {
            Duration::from_millis(500)
        } else {
            Duration::from_millis(50)
        };
        let paths = (0..100_000).map(|n| {
            format!(
                "packages/pkg{:03}/src/module{:02}/component_{:05}.tsx",
                n % 250,
                n % 40,
                n
            )
        });
        let index = FileIndex::from_paths(paths);
        assert_eq!(index.len(), 100_000);

        for query in ["c", "co", "comp", "pkg1", "component_04", "p7mc4", "zzzz"] {
            // The fastest of a few runs: a busy machine slows one run, not all of them.
            let (found, elapsed) = (0..5)
                .map(|_| {
                    let started = Instant::now();
                    let found = matching(&index, query, 8);
                    (found, started.elapsed())
                })
                .min_by_key(|(_, elapsed)| *elapsed)
                .unwrap();
            assert!(elapsed < budget, "`{query}` took {elapsed:?}");
            assert_eq!(found.is_empty(), query == "zzzz", "`{query}`");
        }
    }
}
