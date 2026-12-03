//! What a turn cut short by [`Command::Interrupt`](crate::Command::Interrupt) leaves behind: what
//! it kept, what it cut, and what still runs, for the host to offer what comes next.

use serde::{Deserialize, Serialize};

/// What [`Command::Resume`](crate::Command::Resume) tells the model, in place of a prompt.
pub(crate) const RESUME: &str = "Go on with what you were doing when I interrupted you.";

/// What an interrupted turn left behind.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interruption {
    edits: Vec<String>,
    results: u32,
    cut: Vec<String>,
    background: u32,
}

impl Interruption {
    pub fn new(edits: Vec<String>, results: u32, cut: Vec<String>, background: u32) -> Self {
        Self {
            edits,
            results,
            cut,
            background,
        }
    }

    /// The files the turn changed, as it left them: [`Command::Undo`](crate::Command::Undo)
    /// puts them back. None when the turn changed nothing, or when the session keeps no snapshots.
    pub fn edits(&self) -> &[String] {
        &self.edits
    }

    /// The results of tool calls the turn kept in the conversation.
    pub fn results(&self) -> u32 {
        self.results
    }

    /// The calls cut before their result, by the id of their [`Event::ToolCall`](crate::Event::ToolCall).
    pub fn cut(&self) -> &[String] {
        &self.cut
    }

    /// The tasks of the session that still run in the background: subagents, commands and
    /// monitors, which [`Command::StopBackground`](crate::Command::StopBackground) stops.
    pub fn background(&self) -> u32 {
        self.background
    }
}
