//! The synchronisation of a source with the journal: what changed since the last observation,
//! and what the source changed under a write of tmrw.

use std::collections::HashMap;

use crate::{Snapshot, Ticket, TicketRef, TicketState};

/// A ticket the source changed after tmrw wrote it: the two versions are kept in the journal and
/// a decision goes to the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub reference: TicketRef,
    pub title: String,
    /// The state tmrw wrote.
    pub written: TicketState,
    /// The state the source shows now.
    pub seen: TicketState,
}

/// What one synchronisation found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// The tickets new or changed since the last observation: one journal row each.
    pub observed: Vec<Ticket>,
    pub conflicts: Vec<Conflict>,
}

/// Compares the snapshots of a source with what the journal last saw, and remembers what tmrw
/// wrote to tell a conflict from a change.
#[derive(Debug, Default)]
pub struct Sync {
    written: HashMap<TicketRef, TicketState>,
}

impl Sync {
    /// Notes that tmrw moved `ticket` to `state` in the source.
    pub fn wrote(&mut self, ticket: TicketRef, state: TicketState) {
        self.written.insert(ticket, state);
    }

    /// The changes of `snapshot` against `last`, the tickets last observed. A written ticket the
    /// source shows in another state is a conflict, reported once.
    pub fn compare(&mut self, snapshot: &Snapshot, last: &[Ticket]) -> Changes {
        let last: HashMap<&TicketRef, &Ticket> = last
            .iter()
            .map(|ticket| (ticket.reference(), ticket))
            .collect();
        let mut changes = Changes::default();
        for ticket in snapshot.tickets() {
            if let Some(written) = self.written.get(ticket.reference()).copied() {
                if ticket.state() != written {
                    changes.conflicts.push(Conflict {
                        reference: ticket.reference().clone(),
                        title: ticket.title().to_owned(),
                        written,
                        seen: ticket.state(),
                    });
                }
                self.written.remove(ticket.reference());
            }
            if last
                .get(ticket.reference())
                .is_none_or(|seen| *seen != ticket)
            {
                changes.observed.push(ticket.clone());
            }
        }
        changes
    }
}
