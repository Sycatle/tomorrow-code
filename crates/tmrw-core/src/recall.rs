//! What the person named and typed earlier, as the core reaches it: the host owns the journal,
//! [`Command::Title`](crate::Command::Title) and [`Command::History`](crate::Command::History)
//! ask it.

/// The title of a session and the prompts typed before.
pub trait Recall: Send + Sync {
    /// The name the person gave `session`, else the one the small model drew; `None` before one.
    fn title(&self, session: &str) -> Option<String>;
    /// The prompts of this directory, or of all when `everywhere`, newest first.
    fn prompts(&self, everywhere: bool) -> Vec<String>;
}
