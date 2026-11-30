use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Past this size, what a read saw is kept as a hash only: a later read of the changed file
/// returns it whole rather than as a diff. Below it, the content is kept for that diff.
const KEEP_CONTENT_BYTES: usize = 64 * 1024;

/// What the session has seen of each file: Read records it, Edit and Write check it before they
/// change a file and refresh it after. Clones share the same state.
#[derive(Clone, Default)]
pub struct FileState(Arc<Mutex<HashMap<PathBuf, Seen>>>);

#[derive(Clone)]
pub(crate) struct Seen {
    len: usize,
    hash: u64,
    /// The text, for a file small enough to diff against.
    pub content: Option<Arc<str>>,
    /// The first line and the line count of the Read that saw it; `None` when Edit or Write
    /// produced the content.
    pub window: Option<(usize, usize)>,
}

impl Seen {
    /// Whether `current` is what was seen.
    pub fn matches(&self, current: &str) -> bool {
        self.len == current.len() && self.hash == hash(current)
    }
}

impl FileState {
    pub(crate) async fn get(&self, path: &Path) -> Option<Seen> {
        let key = key(path).await;
        self.lock().get(&key).cloned()
    }

    pub(crate) async fn record(&self, path: &Path, content: &str, window: Option<(usize, usize)>) {
        let key = key(path).await;
        let seen = Seen {
            len: content.len(),
            hash: hash(content),
            content: (content.len() <= KEEP_CONTENT_BYTES).then(|| content.into()),
            window,
        };
        self.lock().insert(key, seen);
    }

    /// Refuses a change to a file that was never read, or that differs from what was read.
    pub(crate) async fn check_fresh(&self, path: &Path, current: &str) -> Result<(), String> {
        let display = path.display();
        match self.get(path).await {
            None => Err(format!(
                "{display} has not been read in this session. Read it with the Read tool, \
                 then retry."
            )),
            Some(seen) if !seen.matches(current) => Err(format!(
                "{display} has changed since it was read, either by the user or by another \
                 process. Read it again, then retry."
            )),
            Some(_) => Ok(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Seen>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Symlinks and `..` resolve to one entry; a path that does not exist yet stays as given.
async fn key(path: &Path) -> PathBuf {
    tokio::fs::canonicalize(path)
        .await
        .unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn require_absolute(path: &str) -> Result<&Path, String> {
    let path = Path::new(path);
    if path.is_absolute() {
        return Ok(path);
    }
    Err(format!(
        "file_path must be an absolute path, got: {}",
        path.display()
    ))
}
