//! Where the shell of each session is: a `cd` in one Bash command holds for the next ones, as in
//! Claude Code, but never outside the project.
//!
//! The shell says where it ended on its own output, after a marker the host chose; the host takes
//! that line off the output and trusts nothing in it: a directory is kept only when, canonical, it
//! is inside the canonical root of the project, with no `..` in what the shell wrote. The policy
//! reads the same place to resolve the relative paths of a call ([`WorkingDirs::current`]).

use std::collections::{HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tmrw_sandbox::Worktree;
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
    /// The sessions that entered a git worktree: it is their root in place of `root`.
    worktrees: Mutex<HashMap<String, Entered>>,
    /// The sessions `/cd` moved: their new root, as given and canonical.
    moved: Mutex<HashMap<String, (PathBuf, PathBuf)>>,
}

/// A worktree a session entered, and where the session was before.
#[derive(Debug, Clone)]
struct Entered {
    worktree: Worktree,
    /// The worktree with its symlinks resolved.
    canonical: PathBuf,
    before: PathBuf,
}

impl WorkingDirs {
    pub fn new(root: PathBuf) -> Self {
        let canonical_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        Self {
            root,
            canonical_root,
            current: Mutex::default(),
            worktrees: Mutex::default(),
            moved: Mutex::default(),
        }
    }

    /// `/cd`: `session` works in `dir` from now on, its root in place of the launch directory.
    ///
    /// # Errors
    /// `dir` is not a directory.
    pub fn move_to(&self, session: &str, dir: &Path) -> Result<PathBuf, String> {
        let canonical = std::fs::canonicalize(dir)
            .ok()
            .filter(|path| path.is_dir())
            .ok_or_else(|| format!("{} is not a directory", dir.display()))?;
        self.forget(session);
        let mut moved = self.moved.lock().unwrap_or_else(PoisonError::into_inner);
        match canonical == self.canonical_root {
            true => moved.remove(session),
            false => moved.insert(session.to_owned(), (dir.to_path_buf(), canonical.clone())),
        };
        Ok(canonical)
    }

    /// The directory the session was launched in.
    pub fn launch_root(&self) -> &Path {
        &self.root
    }

    /// `session` works in `worktree` from now on: its commands start there, and a `cd` holds
    /// only inside it. The worktree must lie inside the project.
    ///
    /// # Errors
    /// The worktree is not a directory inside the project.
    pub fn enter(&self, session: &str, worktree: Worktree) -> Result<(), String> {
        let canonical = std::fs::canonicalize(worktree.path())
            .ok()
            .filter(|path| path.starts_with(&self.canonical_root) && path.is_dir())
            .ok_or_else(|| {
                format!(
                    "{} is not a directory inside {}",
                    worktree.path().display(),
                    self.root.display()
                )
            })?;
        let before = self.current(session);
        self.forget(session);
        self.entered().insert(
            session.to_owned(),
            Entered {
                worktree,
                canonical,
                before,
            },
        );
        Ok(())
    }

    /// `session` leaves its worktree, back where it was before it entered: that directory, or
    /// the root of the project if it is no longer a place to be. `None` when it was in none.
    pub fn leave(&self, session: &str) -> Option<PathBuf> {
        let entered = self.entered().remove(session)?;
        self.forget(session);
        let back = self.inside_root(&entered.before, &self.canonical_root);
        match back {
            Some(dir) if dir != self.canonical_root => {
                self.lock().push_back((session.to_owned(), dir.clone()));
                Some(dir)
            }
            _ => Some(self.root.clone()),
        }
    }

    /// The root of `session`: its worktree, else the directory the session was launched in.
    pub fn root(&self, session: &str) -> PathBuf {
        self.root_of(session).0
    }

    /// The worktree `session` works in, if it entered one.
    pub fn worktree(&self, session: &str) -> Option<Worktree> {
        self.entered()
            .get(session)
            .map(|entered| entered.worktree.clone())
    }

    /// Where the sandbox puts the commands of `session`: the worktree it entered, else the
    /// directory `/cd` moved it to, which its commands start in and write to in place of the
    /// launch directory, with the git directory of a repository there.
    pub fn sandbox_place(&self, session: &str) -> Option<Worktree> {
        if let Some(worktree) = self.worktree(session) {
            return Some(worktree);
        }
        let (_, canonical) = self
            .moved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)
            .cloned()?;
        let git = canonical.join(".git");
        let git_dir = match git.is_dir() {
            true => git,
            false => canonical.clone(),
        };
        Worktree::new(&canonical, &git_dir).ok()
    }

    /// The root of `session`: its worktree, else the project; as given and canonical.
    fn root_of(&self, session: &str) -> (PathBuf, PathBuf) {
        match self.entered().get(session) {
            Some(entered) => (
                entered.worktree.path().to_path_buf(),
                entered.canonical.clone(),
            ),
            None => self
                .moved
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(session)
                .cloned()
                .unwrap_or_else(|| (self.root.clone(), self.canonical_root.clone())),
        }
    }

    /// Where the next command of `session` runs: the directory a `cd` left it in, checked again
    /// now, else its root.
    pub fn current(&self, session: &str) -> PathBuf {
        self.current_or_reset(session).0
    }

    /// [`Self::current`], and a note for the model when the directory it was in is no longer a
    /// place it may be.
    pub(crate) fn current_or_reset(&self, session: &str) -> (PathBuf, Option<String>) {
        let (root, canonical_root) = self.root_of(session);
        let kept = self
            .lock()
            .iter()
            .find(|(known, _)| known == session)
            .map(|(_, dir)| dir.clone());
        let Some(dir) = kept else {
            return (root, None);
        };
        match self.inside_root(&dir, &canonical_root) {
            Some(dir) => (dir, None),
            None => {
                self.forget(session);
                (root.clone(), Some(reset_note(&root)))
            }
        }
    }

    /// Takes where a command of `session` that started in `before` ended, as its shell wrote it:
    /// a note when the session moved, or when it went out of its root and is back there.
    pub(crate) fn settle(&self, session: &str, before: &Path, ended: &str) -> Option<String> {
        let (root, canonical_root) = self.root_of(session);
        let ended = Path::new(ended);
        let Some(dir) = ended
            .is_absolute()
            .then(|| self.inside_root(ended, &canonical_root))
            .flatten()
        else {
            self.forget(session);
            return Some(reset_note(&root));
        };
        if dir == before {
            return None;
        }
        let mut current = self.lock();
        current.retain(|(known, _)| known != session);
        if dir != canonical_root {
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

    /// `dir`, canonical, when it is a directory inside `root` and holds no `..`.
    fn inside_root(&self, dir: &Path, root: &Path) -> Option<PathBuf> {
        if dir.components().any(|part| part == Component::ParentDir) {
            return None;
        }
        let canonical = std::fs::canonicalize(dir).ok()?;
        (canonical.starts_with(root) && canonical.is_dir()).then_some(canonical)
    }

    fn forget(&self, session: &str) {
        self.lock().retain(|(known, _)| known != session);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(String, PathBuf)>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn entered(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entered>> {
        self.worktrees
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where a file tool resolves a path that is absent or relative: the root of the calling session
/// once the tool follows the sessions' directories, else the directory it was given.
#[derive(Debug, Clone)]
pub(crate) enum BaseDir {
    Fixed(PathBuf),
    Sessions(Arc<WorkingDirs>),
}

impl BaseDir {
    pub(crate) fn of_caller(&self) -> PathBuf {
        match self {
            Self::Fixed(dir) => dir.clone(),
            Self::Sessions(dirs) => {
                let session = crate::CALLER.try_with(|caller| caller.session.clone());
                dirs.root(session.as_deref().unwrap_or_default())
            }
        }
    }
}

fn reset_note(root: &Path) -> String {
    format!("Shell cwd was reset to {}", root.display())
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

    #[test]
    fn the_file_tools_start_from_the_root_of_the_calling_session() {
        let (dir, dirs) = project();
        let root = dir.path().canonicalize().unwrap();
        let tree = root.join(".claude/worktrees/w");
        std::fs::create_dir_all(&tree).unwrap();
        let dirs = Arc::new(dirs);
        dirs.enter("s", Worktree::new(&tree, &root.join(".git")).unwrap())
            .unwrap();
        // A `cd` moves the shell, not where the file tools start.
        dirs.settle("t", &root, root.join("sub").to_str().unwrap());
        let base = BaseDir::Sessions(dirs);
        let of = |session: &str| {
            let caller = crate::Caller {
                session: session.into(),
                ..crate::Caller::default()
            };
            crate::CALLER.sync_scope(caller, || base.of_caller())
        };

        assert_eq!(of("s"), tree);
        assert_eq!(of("t"), dir.path());
        assert_eq!(base.of_caller(), dir.path(), "out of a call");
        assert_eq!(BaseDir::Fixed("/f".into()).of_caller(), Path::new("/f"));
    }

    #[test]
    fn a_session_in_a_worktree_stays_inside_it_and_comes_back() {
        let (dir, dirs) = project();
        let root = dir.path().canonicalize().unwrap();
        let tree = root.join(".claude/worktrees/w");
        std::fs::create_dir_all(tree.join("src")).unwrap();
        dirs.settle("s", &root, root.join("sub").to_str().unwrap());
        let worktree = Worktree::new(&tree, &root.join(".git")).unwrap();

        dirs.enter("s", worktree.clone()).unwrap();
        assert_eq!(dirs.current("s"), tree);
        assert_eq!(dirs.current("t"), dir.path(), "another session stays");
        assert!(
            dirs.settle("s", &tree, tree.join("src").to_str().unwrap())
                .is_some()
        );
        assert_eq!(dirs.current("s"), tree.join("src"));
        let note = dirs
            .settle("s", &tree, root.join("sub").to_str().unwrap())
            .unwrap();
        assert_eq!(note, format!("Shell cwd was reset to {}", tree.display()));
        assert_eq!(dirs.worktree("s"), Some(worktree));

        assert_eq!(dirs.leave("s"), Some(root.join("sub")));
        assert_eq!(dirs.current("s"), root.join("sub"));
        assert_eq!(dirs.leave("s"), None);
        let outside = tempfile::tempdir().unwrap();
        let elsewhere = Worktree::new(outside.path(), outside.path()).unwrap();
        assert!(dirs.enter("s", elsewhere).is_err());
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
