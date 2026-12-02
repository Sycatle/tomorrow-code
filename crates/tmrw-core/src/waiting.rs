//! The other sessions that wait for the user: a question, a permission, a plan to approve. The
//! screen shows them at the right of its footer, before the worktree and the branch. Nothing
//! tells them yet: the sessions of other processes are known to the daemon only.

use serde::{Deserialize, Serialize};

/// A session that waits for the user, and since when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingSession {
    title: String,
    since: u64,
}

impl WaitingSession {
    /// The session called `title`, waiting since `since` (Unix seconds).
    pub fn new(title: String, since: u64) -> Self {
        Self { title, since }
    }

    /// What the session is called: its first prompt or the title it was given.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// Since when it waits, in Unix seconds.
    pub fn since(&self) -> u64 {
        self.since
    }
}
