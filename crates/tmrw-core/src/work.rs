//! What the daemon tells its clients of the work: the changes a synchronisation found in the
//! tickets and the objectives of a source, as deltas.

use serde::{Deserialize, Serialize};

/// One change of the work, as the daemon's synchronisation saw it in a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkEvent {
    /// A ticket is new, or changed since the last observation. `previous` is its former state,
    /// `None` for a ticket seen for the first time.
    TicketChanged {
        source: String,
        reference: String,
        title: String,
        state: String,
        previous: Option<String>,
    },
    /// The source changed a ticket after tmrw wrote it: a decision goes to the person.
    TicketConflict {
        source: String,
        reference: String,
        title: String,
        written: String,
        seen: String,
    },
    /// The objectives of the source are not the ones of the last synchronisation.
    ObjectivesChanged {
        source: String,
        objectives: Vec<String>,
    },
    /// The source could not be read.
    SyncFailed { source: String, message: String },
}
