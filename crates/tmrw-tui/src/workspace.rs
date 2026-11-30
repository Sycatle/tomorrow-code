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
