//! One snapshot of the project before each turn that changes files, and what the user does with
//! them: take the last such turn back (`/undo`), or look at what changed (`/diff`).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use serde_json::Value;
use tmrw_provider::{ToolContent, ToolSpec};

use crate::shadow::{ShadowError, ShadowRepo};
use crate::{Failure, Tool};

/// The snapshots of one session, kept in the shadow git of its project under
/// `refs/tmrw/<session>/<time>`. The commit message names the session and the turn, so that the
/// journal of the session says which snapshot belongs to which prompt.
///
/// The host marks each turn with [`Self::begin_turn`]; the first tool of the turn that changes
/// files ([`Checkpointed`]) takes the snapshot, whatever the number of tools that follow. The
/// session is the one the screen shows: the host tells it with [`Self::follow`] when `/clear` or
/// `/resume` opens another.
#[derive(Debug)]
pub struct Checkpoints {
    repo: ShadowRepo,
    state: Mutex<State>,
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
    /// The time in the name of the last snapshot this process took.
    last_millis: u128,
}

impl Checkpoints {
    pub fn new(repo: ShadowRepo, session: impl Into<String>) -> Self {
        Self {
            repo,
            state: Mutex::new(State {
                session: session.into(),
                ..State::default()
            }),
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
    }

    /// A new turn starts: its first change takes a snapshot.
    pub fn begin_turn(&self) {
        let mut state = self.state();
        state.turn += 1;
        state.taken = false;
    }

    /// Whether the turn still waits for its snapshot.
    pub fn pending(&self) -> bool {
        !self.state().taken
    }

    /// Takes the snapshot of the turn unless it has one. A failure is kept to be told by the next
    /// [`Self::undo`] or diff: a tool never fails for it.
    pub fn before_mutation(&self) {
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
        let reference = format!("{}{millis:020}", Self::prefix(&state));
        state.failure = self.repo.snapshot(&reference, &message).err();
    }

    /// Puts the files back as they were before the last turn that changed them, and forgets that
    /// snapshot: the next call goes one turn further back. Returns the paths it touched, `None`
    /// when no turn changed files.
    ///
    /// # Errors
    /// The shadow git cannot restore, or no snapshot could be taken.
    pub fn undo(&self) -> Result<Option<Vec<String>>, ShadowError> {
        let state = self.state();
        let Some(last) = self.references(&state)?.pop() else {
            return Ok(None);
        };
        let touched = self.repo.restore(&last)?;
        self.repo.forget(&last)?;
        Ok(Some(touched))
    }

    /// What the last turn that changed files changed, as a unified diff. Empty when none did.
    ///
    /// # Errors
    /// The shadow git cannot be read, or no snapshot could be taken.
    pub fn diff_last_turn(&self) -> Result<String, ShadowError> {
        let state = self.state();
        match self.references(&state)?.pop() {
            Some(last) => self.repo.diff_since(&last),
            None => Ok(String::new()),
        }
    }

    /// What the session changed since its first snapshot, as a unified diff.
    ///
    /// # Errors
    /// The shadow git cannot be read, or no snapshot could be taken.
    pub fn diff_session(&self) -> Result<String, ShadowError> {
        let state = self.state();
        match self.references(&state)?.first() {
            Some(first) => self.repo.diff_since(first),
            None => Ok(String::new()),
        }
    }

    /// The snapshots of the session, oldest first. When there is none and the last attempt
    /// failed, that failure.
    fn references(&self, state: &State) -> Result<Vec<String>, ShadowError> {
        let references = self.repo.references(&Self::prefix(state))?;
        match (&state.failure, references.is_empty()) {
            (Some(failure), true) => Err(failure.clone()),
            _ => Ok(references),
        }
    }

    fn prefix(state: &State) -> String {
        format!("refs/tmrw/{}/", state.session)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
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

    /// Git runs on a thread of its own: the snapshot of a big project does not hold the runtime.
    async fn snapshot(&self) {
        if self.checkpoints.pending() {
            let checkpoints = self.checkpoints.clone();
            let _ = tokio::task::spawn_blocking(move || checkpoints.before_mutation()).await;
        }
    }
}

impl<T: Tool> Tool for Checkpointed<T> {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    fn concurrent(&self) -> bool {
        self.inner.concurrent()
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
}
