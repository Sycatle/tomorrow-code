//! Where the tickets of a project live: the seam each adapter implements (backlog file, GitHub).

use std::future::Future;

use crate::{Error, Snapshot, TicketRef, TicketState};

/// A ticket tmrw is asked to create, on an explicit request only (« Nouveau ticket », D6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTicket {
    pub title: String,
    /// The objective it goes under.
    pub objective: Option<String>,
    /// The epic it is a child of.
    pub parent: Option<TicketRef>,
}

/// A source of tickets. It is the truth: [`TicketSource::snapshot`] reads it as it is now, and
/// the writes only change states (decision D6).
pub trait TicketSource {
    /// What identifies the source in the journal: `backlog:<path>`, `github:<owner>/<repo>`.
    fn id(&self) -> &str;

    /// The objectives and tickets of the source now.
    fn snapshot(&mut self) -> impl Future<Output = Result<Snapshot, Error>> + Send;

    /// Creates a ticket and returns its reference.
    fn create(
        &mut self,
        ticket: NewTicket,
    ) -> impl Future<Output = Result<TicketRef, Error>> + Send;

    /// Moves a ticket to `state`: delivered checks its box or closes its issue.
    fn set_state(
        &mut self,
        ticket: &TicketRef,
        state: TicketState,
    ) -> impl Future<Output = Result<(), Error>> + Send;

    /// Gives a ticket to `assignee`, or to nobody.
    fn assign(
        &mut self,
        ticket: &TicketRef,
        assignee: Option<&str>,
    ) -> impl Future<Output = Result<(), Error>> + Send;
}
