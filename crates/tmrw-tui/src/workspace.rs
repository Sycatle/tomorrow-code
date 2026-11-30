//! What the screen asks of the project's files: take the last turn back, show what changed.
//! The host implements it over whatever keeps the snapshots; the screen knows nothing of it.

use std::fmt;

/// What the user asked `/undo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undo {
    /// No turn changed files.
    Nothing,
    /// The files are back as they were; the paths it touched (none when the turn left them as
    /// they were).
    Restored(Vec<String>),
}

/// How far back `/diff` looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffScope {
    /// Since the first snapshot of the session.
    Session,
    /// Since the snapshot before the last turn that changed files.
    LastTurn,
}

/// What the screen asks of the files besides marking a turn. `undo` and `diff` may run git over a
/// whole project: the screen calls them from a blocking task, never from its own thread.
pub trait Workspace: Send + Sync + fmt::Debug {
    /// A prompt is sent: a turn starts, and the first change it makes takes a snapshot.
    fn begin_turn(&self);

    /// Puts the files back as they were before the last turn that changed them.
    ///
    /// # Errors
    /// A message for the user.
    fn undo(&self) -> Result<Undo, String>;

    /// The changes of `scope` as a unified diff; empty when there are none.
    ///
    /// # Errors
    /// A message for the user.
    fn diff(&self, scope: DiffScope) -> Result<String, String>;
}

/// What `/undo` and `/diff` ask of the [`Workspace`], to run away from the screen's thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Job {
    Undo,
    Diff(DiffScope),
}

/// What a [`Job`] came to, for the screen to show.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JobOutcome {
    Undone(Result<Undo, String>),
    Diffed(DiffScope, Result<String, String>),
}

impl Job {
    /// The command that asked for it.
    pub(crate) fn command(self) -> &'static str {
        match self {
            Self::Undo => "/undo",
            Self::Diff(_) => "/diff",
        }
    }

    /// Does the job. Blocking.
    pub(crate) fn run(self, workspace: &dyn Workspace) -> JobOutcome {
        match self {
            Self::Undo => JobOutcome::Undone(workspace.undo()),
            Self::Diff(scope) => JobOutcome::Diffed(scope, workspace.diff(scope)),
        }
    }

    /// The outcome of a job whose task died before it answered.
    pub(crate) fn lost(self, message: String) -> JobOutcome {
        match self {
            Self::Undo => JobOutcome::Undone(Err(message)),
            Self::Diff(scope) => JobOutcome::Diffed(scope, Err(message)),
        }
    }
}
