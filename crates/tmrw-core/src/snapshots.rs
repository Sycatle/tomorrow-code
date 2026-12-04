//! The snapshots of the files a session's turns change, and what its host asks of them:
//! take the last such turn back ([`Command::Undo`](crate::Command::Undo)) or show what changed
//! ([`Command::Diff`](crate::Command::Diff)).

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tmrw_tools::{Checkpoints, TurnReview};
use tokio::sync::mpsc;

use crate::{Event, SessionId};

/// How far back a diff looks.
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffScope {
    /// Since the first snapshot of the session.
    Session,
    /// Since the snapshot before the last turn that changed files.
    LastTurn,
}

/// What an undo did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Undo {
    /// No turn changed files.
    Nothing,
    /// The files are back as they were; the paths it touched (none when the turn left them as
    /// they were).
    Restored { paths: Vec<String> },
}

/// The commit the user's repository had checked out at a snapshot, and the one it has now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadMoved {
    pub from: String,
    pub to: String,
}

/// Why the snapshots could not answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum SnapshotError {
    /// The session keeps no snapshots (a headless run).
    Unavailable,
    /// The shadow git failed, or no snapshot could be taken: a message for the user.
    Failed { message: String },
}

/// The snapshots of one session's turns: the session marks its turns, and answers the undos and
/// the diffs its host asks for. Git may run over a whole project: it runs on a blocking thread.
#[derive(Clone)]
pub(crate) struct Snapshots {
    checkpoints: Option<Arc<Checkpoints>>,
    session: SessionId,
    events: mpsc::Sender<Event>,
}

impl Snapshots {
    /// The snapshots of `session`, kept by `checkpoints` (`None`: the session keeps none). The
    /// checkpoints follow the session from now on.
    pub(crate) fn new(
        checkpoints: Option<Arc<Checkpoints>>,
        session: SessionId,
        events: mpsc::Sender<Event>,
    ) -> Self {
        if let Some(checkpoints) = &checkpoints {
            checkpoints.follow(&session.0);
        }
        Self {
            checkpoints,
            session,
            events,
        }
    }

    /// A turn starts: its first change takes a snapshot.
    pub(crate) fn begin_turn(&self) {
        if let Some(checkpoints) = &self.checkpoints {
            checkpoints.begin_turn();
        }
    }

    /// The files the turn in progress changed, as they stand: none when it took no snapshot, or
    /// when the snapshots cannot tell.
    pub(crate) async fn turn_edits(&self) -> Vec<String> {
        if self
            .checkpoints
            .as_ref()
            .is_none_or(|checkpoints| checkpoints.pending())
        {
            return Vec::new();
        }
        self.blocking(|checkpoints| {
            checkpoints
                .review()
                .map(|review| {
                    review
                        .files()
                        .iter()
                        .map(|file| file.path().to_owned())
                        .collect()
                })
                .map_err(|error| error.to_string())
        })
        .await
        .unwrap_or_default()
    }

    /// Puts the files back as they were before the last turn that changed them: the event that
    /// says what came of it.
    pub(crate) async fn undo(&self) -> Event {
        let undo = self
            .blocking(|checkpoints| match checkpoints.undo() {
                Ok(Some(paths)) => Ok(Undo::Restored { paths }),
                Ok(None) => Ok(Undo::Nothing),
                Err(error) => Err(error.to_string()),
            })
            .await;
        Event::Undone {
            session_id: self.session.clone(),
            undo,
        }
    }

    /// Takes back the last undo: the event that says what came of it.
    pub(crate) async fn redo(&self) -> Event {
        let undo = self
            .blocking(|checkpoints| match checkpoints.redo() {
                Ok(Some(paths)) => Ok(Undo::Restored { paths }),
                Ok(None) => Ok(Undo::Nothing),
                Err(error) => Err(error.to_string()),
            })
            .await;
        Event::Undone {
            session_id: self.session.clone(),
            undo,
        }
    }

    /// Puts the files back as they were before the first snapshot taken at `since_ms` or later
    /// (`/rewind`), and forgets the snapshots from there on.
    /// Tells too whether the user's git moved to another commit since that snapshot: the files
    /// go back all the same.
    pub(crate) async fn restore_since(
        &self,
        since_ms: i64,
    ) -> (Result<Undo, SnapshotError>, Option<HeadMoved>) {
        let since = u128::try_from(since_ms).unwrap_or_default();
        let restored = self
            .blocking(move |checkpoints| {
                let moved = checkpoints.head_moved_since(since);
                match checkpoints.restore_since(since) {
                    Ok(Some(paths)) => Ok((Undo::Restored { paths }, moved)),
                    Ok(None) => Ok((Undo::Nothing, None)),
                    Err(error) => Err(error.to_string()),
                }
            })
            .await;
        match restored {
            Ok((undo, moved)) => (Ok(undo), moved.map(|(from, to)| HeadMoved { from, to })),
            Err(error) => (Err(error), None),
        }
    }

    /// Tells the changes of `scope` with an [`Event::Diff`], without waiting: a turn that runs
    /// goes on meanwhile.
    pub(crate) fn diff(&self, scope: DiffScope) {
        let snapshots = self.clone();
        tokio::spawn(async move {
            let patch = snapshots
                .blocking(move |checkpoints| {
                    match scope {
                        DiffScope::Session => checkpoints.diff_session(),
                        DiffScope::LastTurn => checkpoints.diff_last_turn(),
                    }
                    .map_err(|error| error.to_string())
                })
                .await;
            // Nobody listens any more: nothing to tell.
            let _ = snapshots
                .events
                .send(Event::Diff {
                    session_id: snapshots.session.clone(),
                    scope,
                    patch,
                })
                .await;
        });
    }

    /// The snapshot the turn took, when it changed files.
    pub(crate) fn turn_snapshot(&self) -> Option<String> {
        self.checkpoints.as_ref()?.snapshot()
    }

    /// Tells the review of the turn of `snapshot`, or of the last turn that changed files, with
    /// an [`Event::Review`], without waiting.
    pub(crate) fn review(&self, snapshot: Option<String>) {
        let snapshots = self.clone();
        tokio::spawn(async move {
            let event = snapshots
                .reviewed(snapshot, |checkpoints, snapshot| {
                    checkpoints.review_of(snapshot)
                })
                .await;
            // Nobody listens any more: nothing to tell.
            let _ = snapshots.events.send(event).await;
        });
    }

    /// Takes back, from the turn of `snapshot` or the last turn that changed files, the hunk of
    /// `path` that starts at line `hunk` of the snapshot, or the whole file: the review that
    /// follows, and what the model is to learn of it once something was taken back.
    pub(crate) async fn revert(
        &self,
        snapshot: Option<String>,
        path: String,
        hunk: Option<u32>,
    ) -> (Event, Option<String>) {
        let what = match hunk {
            Some(line) => format!("the change at line {line} of {path}"),
            None => format!("every change of {path}"),
        };
        let event = self
            .reviewed(snapshot, move |checkpoints, snapshot| {
                checkpoints.revert_in(snapshot, &path, hunk)
            })
            .await;
        let note = match &event {
            Event::Review {
                review: Ok(review), ..
            } => {
                let turn = match review.earlier() {
                    true => "an earlier turn",
                    false => "the last turn that changed files",
                };
                Some(format!(
                    "The user took back {what} made by {turn}. What the tool results of that \
                     turn said about it is out of date."
                ))
            }
            _ => None,
        };
        (event, note)
    }

    async fn reviewed(
        &self,
        snapshot: Option<String>,
        work: impl FnOnce(&Checkpoints, Option<&str>) -> Result<TurnReview, tmrw_tools::ShadowError>
        + Send
        + 'static,
    ) -> Event {
        let asked = snapshot.clone();
        let review = self
            .blocking(move |checkpoints| {
                work(checkpoints, asked.as_deref()).map_err(|error| error.to_string())
            })
            .await;
        Event::Review {
            session_id: self.session.clone(),
            review,
            snapshot,
        }
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Checkpoints) -> Result<T, String> + Send + 'static,
    ) -> Result<T, SnapshotError> {
        let checkpoints = self.checkpoints.clone().ok_or(SnapshotError::Unavailable)?;
        tokio::task::spawn_blocking(move || work(&checkpoints))
            .await
            .unwrap_or_else(|error| Err(format!("the task stopped: {error}")))
            .map_err(|message| SnapshotError::Failed { message })
    }
}

#[cfg(test)]
mod tests {
    use tmrw_tools::ShadowRepo;

    use super::*;

    fn snapshots(checkpoints: Option<Arc<Checkpoints>>) -> (Snapshots, mpsc::Receiver<Event>) {
        let (events, received) = mpsc::channel(4);
        (
            Snapshots::new(checkpoints, SessionId("s".into()), events),
            received,
        )
    }

    async fn diff(
        snapshots: &Snapshots,
        events: &mut mpsc::Receiver<Event>,
        scope: DiffScope,
    ) -> String {
        snapshots.diff(scope);
        match events.recv().await {
            Some(Event::Diff {
                scope: told,
                patch: Ok(patch),
                ..
            }) if told == scope => patch,
            other => panic!("no diff: {other:?}"),
        }
    }

    fn undone(event: Event) -> Result<Undo, SnapshotError> {
        match event {
            Event::Undone { undo, .. } => undo,
            other => panic!("not an undo: {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_snapshots_follow_the_turns_of_the_session() {
        let project = tempfile::tempdir().unwrap();
        let shadow = tempfile::tempdir().unwrap();
        let file = project.path().join("f.txt");
        std::fs::write(&file, "before").unwrap();
        let checkpoints = Arc::new(Checkpoints::new(
            ShadowRepo::for_project(shadow.path(), project.path()),
            "another",
        ));
        let (snapshots, mut events) = snapshots(Some(checkpoints.clone()));

        assert_eq!(undone(snapshots.undo().await), Ok(Undo::Nothing));
        snapshots.begin_turn();
        checkpoints.before_mutation();
        std::fs::write(&file, "after").unwrap();

        let patch = diff(&snapshots, &mut events, DiffScope::LastTurn).await;
        assert!(
            patch.contains("-before") && patch.contains("+after"),
            "{patch}"
        );
        assert_eq!(
            diff(&snapshots, &mut events, DiffScope::Session).await,
            patch
        );
        assert_eq!(
            undone(snapshots.undo().await),
            Ok(Undo::Restored {
                paths: vec!["f.txt".into()]
            })
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before");
    }

    fn reviewed(event: Event) -> TurnReview {
        match event {
            Event::Review {
                review: Ok(review), ..
            } => review,
            other => panic!("no review: {other:?}"),
        }
    }

    #[tokio::test]
    async fn the_review_of_the_last_turn_and_a_file_taken_back() {
        let project = tempfile::tempdir().unwrap();
        let shadow = tempfile::tempdir().unwrap();
        let file = project.path().join("f.txt");
        std::fs::write(&file, "before\n").unwrap();
        let checkpoints = Arc::new(Checkpoints::new(
            ShadowRepo::for_project(shadow.path(), project.path()),
            "s",
        ));
        let (snapshots, mut events) = snapshots(Some(checkpoints.clone()));
        snapshots.begin_turn();
        checkpoints.before_mutation();
        std::fs::write(&file, "after\n").unwrap();

        let snapshot = snapshots.turn_snapshot();
        assert!(snapshot.is_some(), "the turn's snapshot");
        snapshots.review(snapshot.clone());
        let review = reviewed(events.recv().await.unwrap());
        assert_eq!(review.files()[0].path(), "f.txt");
        assert_eq!((review.added(), review.removed()), (1, 1));

        let (event, note) = snapshots.revert(snapshot, "f.txt".into(), None).await;
        let review = reviewed(event);
        assert!(review.files()[0].undone());
        assert_eq!(
            note.as_deref(),
            Some(
                "The user took back every change of f.txt made by the last turn that changed \
                 files. What the tool results of that turn said about it is out of date."
            )
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before\n");
    }

    #[tokio::test]
    async fn the_edits_of_a_turn_are_those_it_made_since_its_own_snapshot() {
        let project = tempfile::tempdir().unwrap();
        let shadow = tempfile::tempdir().unwrap();
        let file = project.path().join("f.txt");
        std::fs::write(&file, "before\n").unwrap();
        let checkpoints = Arc::new(Checkpoints::new(
            ShadowRepo::for_project(shadow.path(), project.path()),
            "s",
        ));
        let (snapshots, _events) = snapshots(Some(checkpoints.clone()));
        snapshots.begin_turn();
        checkpoints.before_mutation();
        std::fs::write(&file, "after\n").unwrap();
        assert_eq!(snapshots.turn_edits().await, ["f.txt"]);

        snapshots.begin_turn();
        assert!(
            snapshots.turn_edits().await.is_empty(),
            "a turn that took no snapshot changed nothing"
        );
        assert!(self::snapshots(None).0.turn_edits().await.is_empty());
    }

    #[tokio::test]
    async fn a_session_without_snapshots_says_so() {
        let (snapshots, mut events) = snapshots(None);
        snapshots.begin_turn();

        assert_eq!(
            undone(snapshots.undo().await),
            Err(SnapshotError::Unavailable)
        );
        snapshots.diff(DiffScope::Session);
        assert!(matches!(
            events.recv().await,
            Some(Event::Diff {
                patch: Err(SnapshotError::Unavailable),
                ..
            })
        ));
    }
}
