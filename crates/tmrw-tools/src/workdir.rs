//! Where the shell of each session is: a `cd` in one Bash command holds for the next ones, as in
//! Claude Code, but never outside the project.
//!
//! The shell says where it ended on its own output, after a marker the host chose; the host takes
//! that line off the output and trusts nothing in it: a directory is kept only when, canonical, it
//! is inside the canonical root of the project, with no `..` in what the shell wrote. The policy
//! reads the same place to resolve the relative paths of a call ([`WorkingDirs::current`]).

use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use tokio::io::{AsyncReadExt, AsyncSeekExt};

/// The sessions whose directory is kept, the most recent last: a subagent that ended leaves its
/// entry, and the oldest go first.
const MAX_SESSIONS: usize = 64;
/// How much of the end of an output the marker is looked for in.
const TAIL_BYTES: u64 = 16 * 1024;

#[derive(Debug)]
pub struct WorkingDirs {
    root: PathBuf,
    /// `root` with its symlinks resolved, once: what a directory must be inside.
    canonical_root: PathBuf,
    current: Mutex<VecDeque<(String, PathBuf)>>,
}

impl WorkingDirs {
    pub fn new(root: PathBuf) -> Self {
        let canonical_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        Self {
            root,
            canonical_root,
            current: Mutex::default(),
        }
    }

    /// Where the next command of `session` runs: the directory a `cd` left it in, checked again
    /// now, else the root.
    pub fn current(&self, session: &str) -> PathBuf {
        self.current_or_reset(session).0
    }

    /// [`Self::current`], and a note for the model when the directory it was in is no longer a
    /// place it may be.
    pub(crate) fn current_or_reset(&self, session: &str) -> (PathBuf, Option<String>) {
        let kept = self
            .lock()
            .iter()
            .find(|(known, _)| known == session)
            .map(|(_, dir)| dir.clone());
        let Some(dir) = kept else {
            return (self.root.clone(), None);
        };
        match self.inside(&dir) {
            Some(dir) => (dir, None),
            None => {
                self.forget(session);
                (self.root.clone(), Some(self.reset_note()))
            }
        }
    }

    /// Takes where a command of `session` that started in `before` ended, as its shell wrote it:
    /// a note when the session moved, or when it went out of the project and is back at the
    /// root.
    pub(crate) fn settle(&self, session: &str, before: &Path, ended: &str) -> Option<String> {
        let ended = Path::new(ended);
        let Some(dir) = ended.is_absolute().then(|| self.inside(ended)).flatten() else {
            self.forget(session);
            return Some(self.reset_note());
        };
        if dir == before {
            return None;
        }
        let mut current = self.lock();
        current.retain(|(known, _)| known != session);
        if dir != self.canonical_root {
            current.push_back((session.to_owned(), dir.clone()));
            while current.len() > MAX_SESSIONS {
                current.pop_front();
            }
        }
        Some(format!(
            "# Environment update - Primary working directory: {} (was {})",
            dir.display(),
            before.display()
        ))
    }

    /// `dir`, canonical, when it is a directory inside the project and holds no `..`.
    fn inside(&self, dir: &Path) -> Option<PathBuf> {
        if dir.components().any(|part| part == Component::ParentDir) {
            return None;
        }
        let canonical = std::fs::canonicalize(dir).ok()?;
        (canonical.starts_with(&self.canonical_root) && canonical.is_dir()).then_some(canonical)
    }

    fn forget(&self, session: &str) {
        self.lock().retain(|(known, _)| known != session);
    }

    fn reset_note(&self) -> String {
        format!("Shell cwd was reset to {}", self.root.display())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(String, PathBuf)>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The line a successful command's shell writes at exit, after its output: a marker no command
/// would print by chance, then where it ended.
pub(crate) struct CwdMarker(String);

impl CwdMarker {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        Self(format!(
            "__tmrw_cwd_{nanos:x}_{}_{}__",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    /// The trap that writes the line when the command succeeded: a failed command does not move
    /// the session, as in Claude Code.
    pub(crate) fn trap(&self) -> String {
        format!(
            "trap '[ $? -eq 0 ] && printf \"\\n%s%s\\n\" {} \"$(pwd -P)\"' EXIT\n",
            self.0
        )
    }

    /// Takes the line off the end of the output file `path`, and returns where the shell said
    /// it ended; `None` when it wrote no line.
    pub(crate) async fn take(&self, path: &Path) -> Option<String> {
        let mut file = tokio::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .await
            .ok()?;
        let len = file.metadata().await.ok()?.len();
        let start = len.saturating_sub(TAIL_BYTES);
        file.seek(std::io::SeekFrom::Start(start)).await.ok()?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail).await.ok()?;
        let needle = format!("\n{}", self.0);
        let at = tail
            .windows(needle.len())
            .rposition(|window| window == needle.as_bytes())?;
        let rest = &tail[at + needle.len()..];
        let ended = String::from_utf8_lossy(rest.split(|&byte| byte == b'\n').next()?);
        let ended = ended.into_owned();
        file.set_len(start + at as u64).await.ok()?;
        Some(ended)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, WorkingDirs) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let dirs = WorkingDirs::new(dir.path().to_path_buf());
        (dir, dirs)
    }

    #[test]
    fn a_directory_is_kept_only_inside_the_project_and_without_dot_dot() {
        let (dir, dirs) = project();
        let root = dir.path().canonicalize().unwrap();
        let sub = root.join("sub");
        assert!(dirs.settle("s", &root, sub.to_str().unwrap()).is_some());
        assert_eq!(dirs.current("s"), sub);

        let dotted = format!("{}/sub/..", root.display());
        let note = dirs.settle("s", &sub, &dotted).unwrap();
        assert!(note.starts_with("Shell cwd was reset"), "{note}");
        assert_eq!(dirs.current("s"), dir.path());

        assert!(
            dirs.settle("s", &root, "/")
                .unwrap()
                .starts_with("Shell cwd")
        );
        assert!(dirs.settle("s", &root, "relative").is_some());
        assert_eq!(dirs.current("s"), dir.path());
    }

    #[test]
    fn a_symlink_out_of_the_project_is_not_a_place_to_stay() {
        let (dir, dirs) = project();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("home")).unwrap();
        let root = dir.path().canonicalize().unwrap();
        let link = root.join("home");
        let note = dirs.settle("s", &root, link.to_str().unwrap()).unwrap();
        assert!(note.starts_with("Shell cwd was reset"), "{note}");
        assert_eq!(dirs.current("s"), dir.path());
    }

    #[test]
    fn a_kept_directory_that_became_a_way_out_is_dropped_before_use() {
        let (dir, dirs) = project();
        let root = dir.path().canonicalize().unwrap();
        dirs.settle("s", &root, root.join("sub").to_str().unwrap());
        std::fs::remove_dir(dir.path().join("sub")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("sub")).unwrap();
        let (current, note) = dirs.current_or_reset("s");
        assert_eq!(current, dir.path());
        assert!(note.is_some());
    }

    #[tokio::test]
    async fn the_marker_line_is_taken_off_the_output() {
        let dir = tempfile::tempdir().unwrap();
        let marker = CwdMarker::new();
        let script = format!("{}cd /; echo out", marker.trap());
        let path = dir.path().join("out");
        let file = std::fs::File::create(&path).unwrap();
        let status = std::process::Command::new("bash")
            .arg("-c")
            .arg(&script)
            .stdout(file)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(marker.take(&path).await.as_deref(), Some("/"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "out\n");

        let failed = format!("{}cd /; false", marker.trap());
        let file = std::fs::File::create(&path).unwrap();
        std::process::Command::new("bash")
            .arg("-c")
            .arg(&failed)
            .stdout(file)
            .status()
            .unwrap();
        assert_eq!(
            marker.take(&path).await,
            None,
            "a failed command does not move"
        );
    }
}
