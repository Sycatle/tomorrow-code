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
    body: Body,
    /// The first line and the line count of the Read that saw it; `None` when Edit or Write
    /// produced the content.
    pub window: Option<(usize, usize)>,
    /// Whether the conversation still holds what was seen: an edit of the context (a masking, a
    /// compaction, a chapter) may have taken it out.
    pub shown: bool,
}

#[derive(Clone)]
enum Body {
    /// The text, for a file small enough to diff against.
    Text(Arc<str>),
    Digest {
        len: usize,
        hash: u64,
    },
}

impl Body {
    fn of(content: &str) -> Self {
        match content.len() <= KEEP_CONTENT_BYTES {
            true => Self::Text(content.into()),
            false => Self::Digest {
                len: content.len(),
                hash: hash(content),
            },
        }
    }
}

/// The most characters of the changed lines told, as Claude Code.
const MAX_SNIPPET_CHARS: usize = 8192;
/// The lines kept around each change, as Claude Code.
const SNIPPET_CONTEXT: usize = 8;

/// The lines of `new` around what changed from `old`, numbered as Read numbers them; removed
/// lines are left out. Cut on a line past [`MAX_SNIPPET_CHARS`], saying how many lines were.
fn changed_lines(old: &str, new: &str) -> String {
    let diff = similar::TextDiff::from_lines(old, new);
    let mut lines = Vec::new();
    for group in diff.grouped_ops(SNIPPET_CONTEXT) {
        for op in group {
            for change in diff.iter_changes(&op) {
                if change.tag() == similar::ChangeTag::Delete {
                    continue;
                }
                let number = change.new_index().map_or(0, |index| index + 1);
                let text = change.value();
                lines.push(format!(
                    "{number}\t{}",
                    text.strip_suffix('\n').unwrap_or(text)
                ));
            }
        }
    }
    let all = lines.join("\n");
    if all.len() <= MAX_SNIPPET_CHARS {
        return all;
    }
    let mut kept = 0;
    let mut len = 0;
    for line in &lines {
        if len + line.len() + 1 > MAX_SNIPPET_CHARS {
            break;
        }
        len += line.len() + 1;
        kept += 1;
    }
    format!(
        "{}\n... [{} lines truncated] ...",
        lines[..kept].join("\n"),
        lines.len() - kept
    )
}

impl Seen {
    /// Whether `current` is what was seen.
    pub fn matches(&self, current: &str) -> bool {
        match &self.body {
            Body::Text(text) => &**text == current,
            Body::Digest { len, hash: seen } => *len == current.len() && *seen == hash(current),
        }
    }

    /// What was seen, when it was kept whole.
    pub fn text(&self) -> Option<&str> {
        match &self.body {
            Body::Text(text) => Some(text),
            Body::Digest { .. } => None,
        }
    }
}

impl FileState {
    pub(crate) async fn get(&self, path: &Path) -> Option<Seen> {
        let key = key(path).await;
        self.lock().get(&key).cloned()
    }

    pub(crate) async fn record(&self, path: &Path, content: &str, window: Option<(usize, usize)>) {
        self.replace(path, content, window).await;
    }

    /// [`Self::record`], returning what the session had seen of the file before.
    pub(crate) async fn replace(
        &self,
        path: &Path,
        content: &str,
        window: Option<(usize, usize)>,
    ) -> Option<Seen> {
        let key = key(path).await;
        self.lock().insert(
            key,
            Seen {
                body: Body::of(content),
                window,
                shown: true,
            },
        )
    }

    /// The context of the conversation was edited: what the reads showed may be gone from it, so
    /// none of them stands for the content any more. What was seen still guards Edit and Write.
    pub fn context_edited(&self) {
        for seen in self.lock().values_mut() {
            seen.shown = false;
        }
    }

    /// The files the conversation still shows that changed on disk since it saw them, each told
    /// once: what it saw becomes the current content. A file small enough to be kept whole comes
    /// with the lines that changed, and one whose changes only removed lines is not told.
    pub fn changed_on_disk(&self) -> Vec<String> {
        let mut seen: Vec<(PathBuf, Seen)> = self
            .lock()
            .iter()
            .filter(|(_, seen)| seen.shown)
            .map(|(path, seen)| (path.clone(), seen.clone()))
            .collect();
        seen.sort_by(|a, b| a.0.cmp(&b.0));
        let mut notes = Vec::new();
        for (path, before) in seen {
            let Ok(current) = std::fs::read_to_string(&path) else {
                continue;
            };
            if before.matches(&current) {
                continue;
            }
            let snippet = before.text().map(|old| changed_lines(old, &current));
            self.lock().insert(
                path.clone(),
                Seen {
                    body: Body::of(&current),
                    window: before.window,
                    shown: true,
                },
            );
            let note = format!(
                "Note: {} changed on disk since you last read it. That's usually deliberate, so \
                 take it as the current state rather than reverting it; if the change looks \
                 wrong, say so rather than undoing it yourself \u{2014} otherwise no need to call \
                 it out.",
                path.display()
            );
            match snippet {
                Some(snippet) if snippet.is_empty() => {}
                Some(snippet) => notes.push(format!(
                    "{note} Here are the relevant changes (shown with line numbers):\n{snippet}"
                )),
                None => notes.push(format!(
                    "{note} The changes are not shown here; use Read if you need the current \
                     content."
                )),
            }
        }
        notes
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
