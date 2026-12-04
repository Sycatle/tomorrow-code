//! One snapshot of the project before each turn that changes files, and what the user does with
//! them: take the last such turn back (`/undo`), or look at what changed (`/diff`).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use serde_json::Value;
use tmrw_provider::{ToolContent, ToolSpec};

use crate::review::{TurnReview, UndoneHunk};
use crate::shadow::{ShadowError, ShadowRepo};
use crate::{Failure, OutputLimit, ReportedCall, Tool};

/// The snapshots of one session, kept in the shadow git of its project under
/// `refs/tmrw/<session>/<time>`. The commit message names the session and the turn, so that the
/// journal of the session says which snapshot belongs to which prompt.
///
/// The host marks each turn with [`Self::begin_turn`]; the first tool of the turn that changes
/// files ([`Checkpointed`]) takes the snapshot, whatever the number of tools that follow. The
/// session is the one the screen shows: the host tells it with [`Self::follow`] when `/clear` or
/// `/resume` opens another.
///
/// The state is only bookkeeping: it is never held while git runs, which the async side would
/// wait for. What serializes the snapshot against the tools of the turn is [`Self::gate`], an
/// async lock; what serializes the sessions and the processes of one project is the lock of the
/// shadow repository.
#[derive(Debug)]
pub struct Checkpoints {
    repo: ShadowRepo,
    state: Mutex<State>,
    /// Held while the snapshot of a turn is taken, so that the tools that follow wait for it.
    gate: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Debug, Default)]
struct State {
    /// The session whose snapshots these are.
    session: String,
    turn: u64,
    /// The turn has its snapshot, or the attempt failed.
    taken: bool,
    /// Why the last snapshot could not be taken.
    failure: Option<ShadowError>,
    /// The snapshot the turn took, once it took one.
    snapshot: Option<String>,
    /// The time in the name of the last snapshot this process took.
    last_millis: u128,
    /// The hunks the user took back since, by the snapshot of the turn that changed them.
    undone: BTreeMap<String, Vec<UndoneHunk>>,
}

impl Checkpoints {
    pub fn new(repo: ShadowRepo, session: impl Into<String>) -> Self {
        Self {
            repo,
            state: Mutex::new(State {
                session: session.into(),
                ..State::default()
            }),
            gate: Arc::default(),
        }
    }

    /// The host opened `session` (`/clear`, `/resume`): the snapshots are now its own, those it
    /// took earlier included, and the next turn starts afresh. Nothing changes for the session
    /// that is already the one followed.
    pub fn follow(&self, session: &str) {
        let mut state = self.state();
        if state.session == session {
            return;
        }
        state.session = session.to_owned();
        state.turn = 0;
        state.taken = false;
        state.failure = None;
        state.snapshot = None;
        state.undone.clear();
    }

    /// A new turn starts: its first change takes a snapshot.
    pub fn begin_turn(&self) {
        let mut state = self.state();
        state.turn += 1;
        state.taken = false;
        state.snapshot = None;
    }

    /// The snapshot the turn took, by its name: what [`Self::review_of`] and [`Self::revert_in`]
    /// take to tell of that turn later. `None` while the turn changed nothing.
    pub fn snapshot(&self) -> Option<String> {
        self.state().snapshot.clone()
    }

    /// Whether the turn still waits for its snapshot.
    pub fn pending(&self) -> bool {
        !self.state().taken
    }

    /// Takes the snapshot of the turn unless it has one, on a thread of its own: git over a big
    /// project does not hold the runtime. The tools of the turn that come meanwhile wait for it
    /// (the gate), and the snapshot goes on to its end if the one that asked is dropped.
    pub async fn ensure_snapshot(self: &Arc<Self>) {
        let gate = self.gate.clone().lock_owned().await;
        if !self.pending() {
            return;
        }
        let checkpoints = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            checkpoints.before_mutation();
            drop(gate);
        })
        .await;
    }

    /// Takes the snapshot of the turn unless it has one; blocking. A failure is kept to be told
    /// by the next [`Self::undo`] or diff: a tool never fails for it.
    pub fn before_mutation(&self) {
        let (reference, message) = {
            let mut state = self.state();
            if state.taken {
                return;
            }
            state.taken = true;
            let message = format!(
                "tmrw snapshot\n\nsession: {}\nturn: {}",
                state.session, state.turn
            );
            // Names sort by time, and two snapshots never share one.
            let millis = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis())
                .max(state.last_millis + 1);
            state.last_millis = millis;
            (format!("{}{millis:020}", Self::prefix(&state)), message)
        };
        let message = match self.repo.user_head() {
            Some(head) => format!("{message}\nhead: {head}"),
            None => message,
        };
        let failure = self.repo.snapshot(&reference, &message).err();
        let mut state = self.state();
        if failure.is_none() {
            state.snapshot = Some(reference);
        }
        state.failure = failure;
    }

    /// Puts the files back as they were before the last turn that changed them, and forgets that
    /// snapshot: the next call goes one turn further back. Returns the paths it touched, `None`
    /// when no turn changed files. The files as they were before the undo are kept
    /// ([`Self::redo`]).
    ///
    /// # Errors
    /// The shadow git cannot restore, or no snapshot could be taken.
    pub fn undo(&self) -> Result<Option<Vec<String>>, ShadowError> {
        let Some(last) = self.references()?.pop() else {
            return Ok(None);
        };
        let touched = self.repo.restore(&last, &self.undone_reference())?;
        self.repo.forget(&last)?;
        // The files are back as they were at that snapshot: what was taken back since, from
        // that turn or an earlier one, may be there again. The reviews read the files anew.
        self.state().undone.clear();
        Ok(Some(touched))
    }

    /// Puts the files back as they were at the first snapshot taken at `since_ms` or later (the
    /// time a prompt was sent: `/rewind`), and forgets that snapshot and the ones after. The files
    /// as they were are kept for [`Self::redo`]. `None` when no turn changed files since.
    ///
    /// # Errors
    /// The shadow git cannot restore, or no snapshot could be taken.
    pub fn restore_since(&self, since_ms: u128) -> Result<Option<Vec<String>>, ShadowError> {
        let later = self.snapshots_since(since_ms)?;
        let Some(first) = later.first() else {
            return Ok(None);
        };
        let touched = self.repo.restore(first, &self.undone_reference())?;
        for reference in &later {
            self.repo.forget(reference)?;
        }
        self.state().undone.clear();
        Ok(Some(touched))
    }

    /// The commit the user's repository had checked out at the first snapshot taken at
    /// `since_ms` or later, and the one it has now, when they differ: `/rewind` puts the files
    /// back over another commit. `None` when they are the same, or when either cannot be told.
    pub fn head_moved_since(&self, since_ms: u128) -> Option<(String, String)> {
        let first = self.snapshots_since(since_ms).ok()?.into_iter().next()?;
        let message = self.repo.message(&first).ok()?;
        let then = message
            .lines()
            .find_map(|line| line.strip_prefix("head: "))?
            .trim()
            .to_owned();
        let now = self.repo.user_head()?;
        (then != now).then_some((then, now))
    }

    /// The snapshots of the session taken at `since_ms` or later, oldest first.
    fn snapshots_since(&self, since_ms: u128) -> Result<Vec<String>, ShadowError> {
        let prefix = Self::prefix(&self.state());
        Ok(self
            .references()?
            .into_iter()
            .filter(|reference| {
                reference
                    .strip_prefix(&prefix)
                    .and_then(|millis| millis.parse::<u128>().ok())
                    .is_some_and(|millis| millis >= since_ms)
            })
            .collect())
    }

    /// Takes back the last [`Self::undo`] (or the last redo): the files go back as they were
    /// before it, and what they are now is kept in their place. `None` when nothing was undone.
    ///
    /// # Errors
    /// The shadow git cannot restore.
    pub fn redo(&self) -> Result<Option<Vec<String>>, ShadowError> {
        let undone = self.undone_reference();
        if !self.repo.references(&undone)?.contains(&undone) {
            return Ok(None);
        }
        self.repo.restore(&undone, &undone).map(Some)
    }

    /// What the last turn that changed files changed, as a unified diff. Empty when none did.
    ///
    /// # Errors
    /// The shadow git cannot be read, or no snapshot could be taken.
    pub fn diff_last_turn(&self) -> Result<String, ShadowError> {
        match self.references()?.pop() {
            Some(last) => self.repo.diff_since(&last),
            None => Ok(String::new()),
        }
    }

    /// What the last turn that changed files changed, file by file, with the hunks the user took
    /// back since ([`Self::revert`]).
    ///
    /// # Errors
    /// The shadow git cannot be read, or no snapshot could be taken.
    pub fn review(&self) -> Result<TurnReview, ShadowError> {
        self.review_of(None)
    }

    /// What the turn of `snapshot` changed, up to the snapshot of the next turn that changed
    /// files, or to now for the last one; the last turn that changed files when `None`. Empty
    /// when no turn changed files.
    ///
    /// # Errors
    /// The shadow git cannot be read, no snapshot could be taken, or the snapshot is gone (its
    /// turn was undone).
    pub fn review_of(&self, snapshot: Option<&str>) -> Result<TurnReview, ShadowError> {
        let Some(span) = self.span(snapshot)? else {
            return Ok(TurnReview::read("", &[]));
        };
        let patch = self.diff_of(&span)?;
        let state = self.state();
        let undone = state.undone.get(&span.from).map_or(&[][..], Vec::as_slice);
        Ok(TurnReview::read(&patch, undone).of_earlier(span.to.is_some()))
    }

    /// Takes back the hunk of `path` that starts at line `hunk` of the snapshot, or the whole
    /// file when `hunk` is `None`, from the last turn that changed files. A file the turn created
    /// or deleted, or a binary one, is taken back whole. Returns the review that follows.
    ///
    /// # Errors
    /// The turn changed no such file or hunk, or the files no longer hold what it wrote.
    pub fn revert(&self, path: &str, hunk: Option<u32>) -> Result<TurnReview, ShadowError> {
        self.revert_in(None, path, hunk)
    }

    /// [`Self::revert`] from the turn of `snapshot`. A later turn may have changed the same
    /// lines since: the change is then not taken back. A file an earlier turn created or deleted,
    /// or a binary one, is taken back only from the last turn that changed files.
    ///
    /// # Errors
    /// The turn changed no such file or hunk, or the files no longer hold what it wrote.
    pub fn revert_in(
        &self,
        snapshot: Option<&str>,
        path: &str,
        hunk: Option<u32>,
    ) -> Result<TurnReview, ShadowError> {
        let Some(span) = self.span(snapshot)? else {
            return Err(ShadowError::new("no turn changed files"));
        };
        let reviewed = self.review_of(Some(&span.from))?;
        let file = reviewed
            .file(path)
            .ok_or_else(|| ShadowError::new(format!("that turn did not change {path}")))?;
        let whole = file.created() || file.deleted() || file.binary();
        let undone = match (hunk.filter(|_| !whole), &span.to) {
            (Some(start), _) => {
                let hunk = file.kept_hunk(start).ok_or_else(|| {
                    ShadowError::new(format!("no change of {path} starts at line {start}"))
                })?;
                self.repo.apply_reverse(&file.patch_of(hunk))?;
                vec![file.taken(hunk)]
            }
            (None, None) => {
                self.repo.restore_file(&span.from, path)?;
                file.kept().collect()
            }
            (None, Some(_)) if whole => {
                return Err(ShadowError::new(format!(
                    "an earlier turn created, deleted or rewrote {path} whole: only the last \
                     turn that changed files takes it back"
                )));
            }
            (None, Some(_)) => {
                let patch = file.patch_of_kept();
                if patch.is_empty() {
                    return Ok(reviewed);
                }
                self.repo.apply_reverse(&patch)?;
                file.kept().collect()
            }
        };
        self.state()
            .undone
            .entry(span.from.clone())
            .or_default()
            .extend(undone);
        self.review_of(Some(&span.from))
    }

    /// The snapshot of a turn and the one of the next turn that changed files (`None` for the
    /// last), for `snapshot`, or the last turn when `None`. `None` when no turn changed files.
    fn span(&self, snapshot: Option<&str>) -> Result<Option<Span>, ShadowError> {
        let references = self.references()?;
        let at = match snapshot {
            None if references.is_empty() => return Ok(None),
            None => references.len() - 1,
            Some(snapshot) => references
                .iter()
                .position(|reference| reference == snapshot)
                .ok_or_else(|| ShadowError::new("that turn was undone: its snapshot is gone"))?,
        };
        Ok(Some(Span {
            from: references[at].clone(),
            to: references.get(at + 1).cloned(),
        }))
    }

    fn diff_of(&self, span: &Span) -> Result<String, ShadowError> {
        match &span.to {
            Some(to) => self.repo.diff_between(&span.from, to),
            None => self.repo.diff_since(&span.from),
        }
    }

    /// What the session changed since its first snapshot, as a unified diff.
    ///
    /// # Errors
    /// The shadow git cannot be read, or no snapshot could be taken.
    pub fn diff_session(&self) -> Result<String, ShadowError> {
        match self.references()?.first() {
            Some(first) => self.repo.diff_since(first),
            None => Ok(String::new()),
        }
    }

    /// The snapshots of the session, oldest first. When there is none and the last attempt
    /// failed, that failure.
    fn references(&self) -> Result<Vec<String>, ShadowError> {
        let (prefix, failure) = {
            let state = self.state();
            (Self::prefix(&state), state.failure.clone())
        };
        let references = self.repo.references(&prefix)?;
        match (failure, references.is_empty()) {
            (Some(failure), true) => Err(failure),
            _ => Ok(references),
        }
    }

    fn prefix(state: &State) -> String {
        format!("refs/tmrw/{}/", state.session)
    }

    /// Where the files as they were before the last undo are kept: one per session.
    fn undone_reference(&self) -> String {
        format!("refs/tmrw-undone/{}", self.state().session)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The turn between two snapshots.
struct Span {
    from: String,
    /// The snapshot of the next turn that changed files; `None` for the last: up to now.
    to: Option<String>,
}

/// Wraps a tool that changes files (Edit, Write, Bash, ...): the first call of a turn takes the
/// snapshot before it runs.
pub struct Checkpointed<T> {
    inner: T,
    checkpoints: Arc<Checkpoints>,
}

impl<T: Tool> Checkpointed<T> {
    pub fn new(inner: T, checkpoints: Arc<Checkpoints>) -> Self {
        Self { inner, checkpoints }
    }

    async fn snapshot(&self) {
        self.checkpoints.ensure_snapshot().await;
    }
}

impl<T: Tool> Tool for Checkpointed<T> {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn concurrent(&self) -> bool {
        self.inner.concurrent()
    }

    fn output_limit(&self, input: &Value) -> OutputLimit {
        self.inner.output_limit(input)
    }

    fn call(&self, input: Value) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.snapshot().await;
            self.inner.call(input).await
        })
    }

    fn call_content(&self, input: Value) -> BoxFuture<'_, Result<ToolContent, Failure>> {
        Box::pin(async move {
            self.snapshot().await;
            self.inner.call_content(input).await
        })
    }

    fn call_reported(&self, input: Value) -> ReportedCall<'_> {
        ReportedCall::reported(Box::pin(async move {
            self.snapshot().await;
            self.inner.call_reported(input).await
        }))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::process::Command;

    use serde_json::json;

    use super::*;

    struct Project {
        dir: tempfile::TempDir,
        shadow: tempfile::TempDir,
    }

    impl Project {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                shadow: tempfile::tempdir().unwrap(),
            }
        }

        fn path(&self, name: &str) -> std::path::PathBuf {
            self.dir.path().join(name)
        }

        fn write(&self, name: &str, content: &str) {
            let path = self.path(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }

        fn read(&self, name: &str) -> String {
            std::fs::read_to_string(self.path(name)).unwrap()
        }

        fn checkpoints(&self, session: &str) -> Checkpoints {
            let repo = ShadowRepo::for_project(self.shadow.path(), self.dir.path());
            Checkpoints::new(repo, session)
        }

        /// The user's own git, with a commit.
        fn user_git(&self) {
            for args in [
                &["init", "--quiet"][..],
                &["add", "."],
                &[
                    "-c",
                    "user.name=u",
                    "-c",
                    "user.email=u@u",
                    "commit",
                    "--quiet",
                    "-m",
                    "first",
                ],
            ] {
                let status = Command::new("git")
                    .args(args)
                    .current_dir(self.dir.path())
                    .status()
                    .unwrap();
                assert!(status.success(), "git {args:?}");
            }
        }
    }

    fn contents(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(root: &Path, dir: &Path, into: &mut BTreeMap<String, Vec<u8>>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, into);
                } else {
                    let name = path.strip_prefix(root).unwrap().display().to_string();
                    into.insert(name, std::fs::read(&path).unwrap());
                }
            }
        }
        let mut into = BTreeMap::new();
        walk(dir, dir, &mut into);
        into
    }

    #[test]
    fn undo_puts_back_a_changed_a_created_and_a_deleted_file() {
        let project = Project::new();
        project.write("kept.txt", "kept");
        project.write("changed.txt", "before");
        project.write("deleted.txt", "gone soon");
        let checkpoints = project.checkpoints("s1");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("changed.txt", "after");
        project.write("deep/new/created.txt", "new");
        std::fs::remove_file(project.path("deleted.txt")).unwrap();

        let touched = checkpoints.undo().unwrap().unwrap();

        assert_eq!(project.read("changed.txt"), "before");
        assert_eq!(project.read("deleted.txt"), "gone soon");
        assert_eq!(project.read("kept.txt"), "kept");
        assert!(!project.path("deep").exists(), "the empty directories go");
        let mut touched = touched;
        touched.sort();
        assert_eq!(
            touched,
            ["changed.txt", "deep/new/created.txt", "deleted.txt"]
        );
    }

    #[test]
    fn a_turn_before_the_last_is_reviewed_and_taken_back_by_its_snapshot() {
        let project = Project::new();
        let lines = (1..=20).map(|n| format!("line {n}\n")).collect::<String>();
        project.write("a.txt", &lines);
        let checkpoints = project.checkpoints("s1");

        checkpoints.begin_turn();
        assert_eq!(checkpoints.snapshot(), None, "nothing changed yet");
        checkpoints.before_mutation();
        let first = checkpoints.snapshot().unwrap();
        let once = lines.replace("line 2\n", "line two\n");
        project.write("a.txt", &once);
        project.write("new.txt", "new\n");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        let twice = once.replace("line 18\n", "line eighteen\n");
        project.write("a.txt", &twice);

        let review = checkpoints.review_of(Some(&first)).unwrap();
        assert!(review.earlier());
        let paths: Vec<&str> = review.files().iter().map(|file| file.path()).collect();
        assert_eq!(paths, ["a.txt", "new.txt"], "up to the next snapshot only");
        assert_eq!((review.added(), review.removed()), (2, 1));
        let last = checkpoints.review().unwrap();
        assert_eq!((last.added(), last.earlier()), (1, false), "the last turn");
        let second = checkpoints.snapshot();
        assert!(!checkpoints.review_of(second.as_deref()).unwrap().earlier());

        let start = review.files()[0].hunks()[0].hunk().old_start();
        let review = checkpoints
            .revert_in(Some(&first), "a.txt", Some(start))
            .unwrap();
        assert_eq!(
            project.read("a.txt"),
            lines.replace("line 18\n", "line eighteen\n"),
            "the later turn's change stays"
        );
        let a = &review.files()[0];
        assert_eq!(a.hunks().len(), 1, "marked, not added: {a:?}");
        assert!(a.undone());
        assert!(
            checkpoints
                .revert_in(Some(&first), "new.txt", None)
                .is_err(),
            "a file an earlier turn created goes back only from the last turn"
        );

        checkpoints.undo().unwrap();
        checkpoints.undo().unwrap();
        assert!(checkpoints.review_of(Some(&first)).is_err(), "undone");
    }

    #[test]
    fn a_hunk_or_a_file_of_the_last_turn_is_taken_back_and_shown_as_undone() {
        let project = Project::new();
        let lines = (1..=20).map(|n| format!("line {n}\n")).collect::<String>();
        project.write("a.txt", &lines);
        let checkpoints = project.checkpoints("s1");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write(
            "a.txt",
            &lines
                .replace("line 2\n", "line two\n")
                .replace("line 18\n", "line eighteen\n"),
        );
        project.write("new.txt", "new\n");

        let review = checkpoints.review().unwrap();
        let paths: Vec<&str> = review.files().iter().map(|file| file.path()).collect();
        assert_eq!(paths, ["a.txt", "new.txt"]);
        let starts: Vec<u32> = review.files()[0]
            .hunks()
            .iter()
            .map(|hunk| hunk.hunk().old_start())
            .collect();
        assert_eq!(starts.len(), 2, "{starts:?}");

        let review = checkpoints.revert("a.txt", Some(starts[1])).unwrap();
        assert_eq!(
            project.read("a.txt"),
            lines.replace("line 2\n", "line two\n"),
            "only the second hunk is taken back"
        );
        let a = &review.files()[0];
        let undone: Vec<bool> = a.hunks().iter().map(|hunk| hunk.undone()).collect();
        assert_eq!(undone, [false, true]);
        assert_eq!((a.added(), a.removed()), (1, 1));

        let review = checkpoints.revert("new.txt", Some(1)).unwrap();
        assert!(
            !project.path("new.txt").exists(),
            "a created file goes whole"
        );
        assert!(review.files()[1].undone());
        assert!(checkpoints.revert("other.txt", None).is_err());

        checkpoints.revert("a.txt", None).unwrap();
        assert_eq!(project.read("a.txt"), lines);
        assert!(
            checkpoints
                .review()
                .unwrap()
                .files()
                .iter()
                .all(|file| file.undone())
        );
    }

    #[test]
    fn the_users_git_is_never_touched_and_their_gitignore_is_respected() {
        let project = Project::new();
        project.write(".gitignore", "secret.env\n");
        project.write("src.txt", "one");
        project.write("secret.env", "token");
        project.user_git();
        let user_git = contents(&project.path(".git"));
        let checkpoints = project.checkpoints("s1");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("src.txt", "two");
        project.write("secret.env", "changed token");
        let diff = checkpoints.diff_last_turn().unwrap();
        checkpoints.undo().unwrap();

        assert_eq!(contents(&project.path(".git")), user_git);
        assert!(diff.contains("+two") && !diff.contains("token"), "{diff}");
        assert_eq!(project.read("src.txt"), "one");
        assert_eq!(
            project.read("secret.env"),
            "changed token",
            "an ignored file is not restored"
        );
        assert_eq!(
            std::fs::read_dir(project.shadow.path()).unwrap().count(),
            1,
            "one shadow repository, outside the project"
        );
    }

    #[test]
    fn a_turn_takes_one_snapshot_and_undo_goes_back_one_turn_at_a_time() {
        let project = Project::new();
        project.write("f.txt", "v0");
        let checkpoints = project.checkpoints("s1");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("f.txt", "v1");
        checkpoints.before_mutation();
        project.write("f.txt", "v2");
        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("f.txt", "v3");

        let turn = checkpoints.diff_last_turn().unwrap();
        let session = checkpoints.diff_session().unwrap();
        assert!(turn.contains("-v2") && turn.contains("+v3"), "{turn}");
        assert!(
            session.contains("-v0") && session.contains("+v3"),
            "{session}"
        );

        checkpoints.undo().unwrap();
        assert_eq!(project.read("f.txt"), "v2");
        checkpoints.undo().unwrap();
        assert_eq!(project.read("f.txt"), "v0");
        assert_eq!(checkpoints.undo().unwrap(), None);
    }

    #[test]
    fn a_session_without_changes_has_nothing_to_undo_or_show() {
        let project = Project::new();
        project.write("f.txt", "v0");
        let checkpoints = project.checkpoints("s1");
        checkpoints.begin_turn();

        assert_eq!(checkpoints.undo().unwrap(), None);
        assert_eq!(checkpoints.diff_session().unwrap(), "");
        assert_eq!(checkpoints.diff_last_turn().unwrap(), "");
    }

    #[test]
    fn two_sessions_of_a_project_keep_their_own_snapshots() {
        let project = Project::new();
        project.write("f.txt", "v0");
        let first = project.checkpoints("a");
        let second = project.checkpoints("b");

        first.begin_turn();
        first.before_mutation();
        project.write("f.txt", "v1");

        assert_eq!(second.undo().unwrap(), None);
        assert_eq!(first.undo().unwrap().unwrap(), ["f.txt"]);
    }

    #[test]
    fn dependencies_and_build_output_are_not_snapshotted_and_the_project_is_not_written() {
        let project = Project::new();
        let left_out = [
            "node_modules/pkg/index.js",
            "target/debug/app",
            ".venv/lib/a.py",
            "dist/bundle.js",
            "build/out.o",
            ".next/cache/page",
            "pkg/__pycache__/m.pyc",
        ];
        project.write("src.txt", "one");
        for name in left_out {
            project.write(name, "before");
        }
        let before = contents(project.dir.path());
        let checkpoints = project.checkpoints("s1");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("src.txt", "two");
        for name in left_out {
            project.write(name, "after");
        }
        let diff = checkpoints.diff_last_turn().unwrap();
        let touched = checkpoints.undo().unwrap().unwrap();

        assert!(diff.contains("+two") && !diff.contains("after"), "{diff}");
        assert_eq!(touched, ["src.txt"]);
        assert_eq!(project.read("src.txt"), "one");
        for name in left_out {
            assert_eq!(project.read(name), "after", "{name} is left alone");
        }
        let mut expected = before;
        for name in left_out {
            expected.insert(name.to_owned(), b"after".to_vec());
        }
        expected.insert("src.txt".to_owned(), b"one".to_vec());
        assert_eq!(contents(project.dir.path()), expected);
    }

    #[test]
    fn the_exclusions_are_written_again_to_a_shadow_repository_that_lost_them() {
        let project = Project::new();
        project.write("src.txt", "one");
        project.write("node_modules/a.js", "before");
        let checkpoints = project.checkpoints("s1");
        checkpoints.begin_turn();
        checkpoints.before_mutation();
        let git_dir = std::fs::read_dir(project.shadow.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::remove_file(git_dir.join("info/exclude")).unwrap();

        project.write("src.txt", "two");
        project.write("node_modules/a.js", "after");
        let diff = checkpoints.diff_session().unwrap();

        assert!(diff.contains("+two") && !diff.contains("after"), "{diff}");
        assert!(git_dir.join("info/exclude").is_file(), "written again");
    }

    #[test]
    fn a_file_over_the_size_limit_is_left_out_and_left_alone() {
        let project = Project::new();
        project.write("small.txt", "one");
        project.write("big.bin", &"x".repeat(200));
        project.write("odd [name]*.bin", &"y".repeat(200));
        let repo = ShadowRepo::for_project(project.shadow.path(), project.dir.path())
            .with_max_file_size(100);
        let checkpoints = Checkpoints::new(repo, "s1");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("small.txt", "two");
        project.write("big.bin", &"z".repeat(300));
        project.write("odd [name]*.bin", &"z".repeat(300));
        project.write("born-big.bin", &"w".repeat(300));
        let diff = checkpoints.diff_last_turn().unwrap();
        let touched = checkpoints.undo().unwrap().unwrap();

        assert!(diff.contains("+two") && !diff.contains("zzz"), "{diff}");
        assert_eq!(touched, ["small.txt"]);
        assert_eq!(project.read("small.txt"), "one");
        assert_eq!(project.read("big.bin"), "z".repeat(300));
        assert_eq!(project.read("odd [name]*.bin"), "z".repeat(300));
        assert_eq!(project.read("born-big.bin"), "w".repeat(300));
    }

    #[test]
    fn the_snapshots_follow_the_session_the_host_opens() {
        let project = Project::new();
        project.write("f.txt", "v0");
        let checkpoints = project.checkpoints("a");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("f.txt", "v1");

        checkpoints.follow("b");
        assert_eq!(checkpoints.undo().unwrap(), None, "b has no snapshot yet");
        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("f.txt", "v2");
        assert!(checkpoints.diff_last_turn().unwrap().contains("-v1"));
        assert_eq!(checkpoints.undo().unwrap().unwrap(), ["f.txt"]);
        assert_eq!(project.read("f.txt"), "v1");

        checkpoints.follow("a");
        checkpoints.follow("a");
        assert_eq!(checkpoints.undo().unwrap().unwrap(), ["f.txt"]);
        assert_eq!(project.read("f.txt"), "v0");
    }

    #[test]
    fn an_undo_can_be_taken_back_and_the_redo_too() {
        let project = Project::new();
        project.write("f.txt", "v0");
        let checkpoints = project.checkpoints("s1");
        assert_eq!(checkpoints.redo().unwrap(), None, "nothing undone yet");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("f.txt", "v1");
        project.write("new.txt", "n");
        checkpoints.undo().unwrap();
        assert_eq!(project.read("f.txt"), "v0");
        assert!(!project.path("new.txt").exists());

        let mut touched = checkpoints.redo().unwrap().unwrap();
        touched.sort();
        assert_eq!(touched, ["f.txt", "new.txt"]);
        assert_eq!(project.read("f.txt"), "v1");
        assert_eq!(project.read("new.txt"), "n");

        // The state before the redo is kept in turn.
        checkpoints.redo().unwrap().unwrap();
        assert_eq!(project.read("f.txt"), "v0");
    }

    #[test]
    fn the_shadow_repository_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt as _;

        let project = Project::new();
        project.write("f.txt", "v0");
        let checkpoints = project.checkpoints("s1");
        checkpoints.begin_turn();
        checkpoints.before_mutation();

        let git_dir = std::fs::read_dir(project.shadow.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mode = std::fs::metadata(&git_dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        // One made before it was private is closed at the next use.
        std::fs::set_permissions(&git_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        checkpoints.diff_session().unwrap();
        let mode = std::fs::metadata(&git_dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn what_the_global_gitignore_and_the_projects_exclude_leave_out_is_left_out() {
        let project = Project::new();
        project.write("src.txt", "one");
        project.write("scratch.tmp", "one");
        project.write("local-notes.md", "one");
        project.user_git();
        std::fs::write(project.path(".git/info/exclude"), "local-notes.md").unwrap();
        let global = project.shadow.path().join("global-ignore");
        std::fs::write(&global, "*.tmp\n").unwrap();
        let repo = ShadowRepo::for_project(project.shadow.path(), project.dir.path())
            .with_global_ignore(global);
        let checkpoints = Checkpoints::new(repo, "s1");

        checkpoints.begin_turn();
        checkpoints.before_mutation();
        project.write("src.txt", "two");
        project.write("scratch.tmp", "two");
        project.write("local-notes.md", "two");
        let diff = checkpoints.diff_last_turn().unwrap();
        let touched = checkpoints.undo().unwrap().unwrap();

        assert!(diff.contains("+two"), "{diff}");
        assert_eq!(diff.matches("+two").count(), 1, "{diff}");
        assert_eq!(touched, ["src.txt"]);
        assert_eq!(project.read("scratch.tmp"), "two");
        assert_eq!(project.read("local-notes.md"), "two");
    }

    #[test]
    fn two_sessions_that_snapshot_at_once_do_not_trip_over_the_shadow_index() {
        let project = Project::new();
        for n in 0..40 {
            project.write(&format!("dir/f{n}.txt"), "v");
        }
        let repo = ShadowRepo::for_project(project.shadow.path(), project.dir.path());
        let threads = (0..4)
            .map(|n| {
                let checkpoints = Checkpoints::new(repo.clone(), format!("s{n}"));
                std::thread::spawn(move || {
                    for _ in 0..3 {
                        checkpoints.begin_turn();
                        checkpoints.before_mutation();
                        assert!(checkpoints.diff_session().is_ok());
                    }
                    checkpoints.diff_session()
                })
            })
            .collect::<Vec<_>>();
        for thread in threads {
            assert!(thread.join().unwrap().is_ok());
        }
    }

    struct Touch;

    impl Tool for Touch {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                defer_loading: false,
                name: "Touch".into(),
                description: String::new(),
                input_schema: json!({}),
            }
        }

        fn call(&self, _input: Value) -> BoxFuture<'_, Result<String, String>> {
            Box::pin(async { Ok("done".into()) })
        }
    }

    #[tokio::test]
    async fn a_checkpointed_tool_snapshots_before_its_first_call_of_a_turn_only() {
        let project = Project::new();
        project.write("f.txt", "v0");
        let checkpoints = Arc::new(project.checkpoints("s1"));
        let tool = Checkpointed::new(Touch, checkpoints.clone());
        assert_eq!(tool.spec().name, "Touch");

        checkpoints.begin_turn();
        tool.call(json!({})).await.unwrap();
        project.write("f.txt", "v1");
        tool.call_content(json!({})).await.unwrap();
        assert!(!checkpoints.pending());

        assert_eq!(checkpoints.undo().unwrap().unwrap(), ["f.txt"]);
        assert_eq!(project.read("f.txt"), "v0");
        assert_eq!(checkpoints.undo().unwrap(), None);
    }

    #[test]
    fn a_checkpointed_tool_is_bounded_as_the_tool_it_wraps() {
        let project = Project::new();
        let wrapped = Checkpointed::new(
            crate::Read::new(crate::FileState::default()),
            Arc::new(project.checkpoints("s")),
        );
        let large = json!({ "file_path": "/a", "allow_large": true });
        assert_eq!(wrapped.output_limit(&large), OutputLimit::Context);
        assert_eq!(
            wrapped.output_limit(&json!({ "file_path": "/a" })),
            OutputLimit::Unscaled
        );
    }
}
