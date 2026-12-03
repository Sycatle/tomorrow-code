//! What tmrw may write to a ticket source (decision D6): the states of tickets follow the
//! decision boundary, like a command does.

use crate::decision::{Ask, AskKind, Decision};

/// A write to a tracker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerWrite {
    /// A label, an assignee: taking a ticket.
    Take,
    /// Closing a ticket, delivered.
    Close,
    /// Reopening a ticket, a delivery undone.
    Reopen,
    /// A new issue, on an explicit request only.
    Create,
}

/// The answer for `write` on a repository, `public` or not. A private repository takes the
/// states without a question; on a public one the others can be read by anyone and a created
/// issue cannot be taken back, so a person answers.
pub fn tracker_write(write: TrackerWrite, public: bool) -> Decision {
    match (write, public) {
        (TrackerWrite::Create, true) => Decision::Ask(Ask::irreversible_write(
            "creating an issue on a public repository cannot be taken back",
        )),
        (TrackerWrite::Take, _) | (_, false) => Decision::Allow,
        (_, true) => Decision::Ask(Ask::new(
            "this change of a ticket on a public repository is visible to everyone".to_owned(),
            AskKind::Mode,
        )),
    }
}
