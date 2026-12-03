//! What `/undo` and `/diff` ask of the core's snapshots of the files: the screen waits for the
//! answer ([`tmrw_core::Event::Undone`], [`tmrw_core::Event::Diff`]) before it sends a prompt.

use tmrw_core::{Command, DiffScope};

/// A question about the files, asked of the core.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FilesRequest {
    Undo,
    Redo,
    Diff(DiffScope),
}

impl FilesRequest {
    /// The slash command that asked.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Undo => "/undo",
            Self::Redo => "/redo",
            Self::Diff(_) => "/diff",
        }
    }

    /// What the core is sent.
    pub(crate) fn command(self) -> Command {
        match self {
            Self::Undo => Command::Undo,
            Self::Redo => Command::Redo,
            Self::Diff(scope) => Command::Diff { scope },
        }
    }
}
