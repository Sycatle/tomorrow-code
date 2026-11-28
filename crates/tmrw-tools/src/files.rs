use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What the session has seen of each file: Read records it, Edit and Write check it before they
/// change a file and refresh it after. Clones share the same state.
#[derive(Clone, Default)]
pub struct FileState(Arc<Mutex<HashMap<PathBuf, Seen>>>);

#[derive(Clone)]
pub(crate) struct Seen {
    pub content: String,
    /// The first line and the line count of the Read that saw it; `None` when Edit or Write
    /// produced the content.
    pub window: Option<(usize, usize)>,
}

impl FileState {
    pub(crate) fn get(&self, path: &Path) -> Option<Seen> {
        self.lock().get(&key(path)).cloned()
    }

    pub(crate) fn record(&self, path: &Path, content: String, window: Option<(usize, usize)>) {
        self.lock().insert(key(path), Seen { content, window });
    }

    /// Refuses a change to a file that was never read, or that differs from what was read.
    pub(crate) fn check_fresh(&self, path: &Path, current: &str) -> Result<(), String> {
        let display = path.display();
        match self.get(path) {
            None => Err(format!(
                "{display} has not been read in this session. Read it with the Read tool, \
                 then retry."
            )),
            Some(seen) if seen.content != current => Err(format!(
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

/// Symlinks and `..` resolve to one entry; a path that does not exist yet stays as given.
fn key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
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
