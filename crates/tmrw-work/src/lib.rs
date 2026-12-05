//! The domain of the work (ADR 0009, amended on 2026-12-03): objectives, epics and tickets, read
//! from the source where the project keeps them.
//!
//! The source is the truth: tmrw reads a [`Snapshot`] of it and journals what it saw, it never
//! keeps a copy to edit. An epic is a parent ticket, without an entity of its own ([`Epic`]). Each
//! source is a [`TicketSource`]; the first one is the backlog file of the project
//! ([`BacklogFile`]).

mod backlog;
mod github;
mod model;
mod source;
mod sync;

pub use backlog::{BacklogFile, DeliveryDates};
pub use github::{GithubEvent, GithubEvents, GithubSource};
pub use model::{Epic, Objective, Snapshot, Ticket, TicketRef, TicketState};
pub use source::{NewTicket, SourceSetting, TicketSource};
pub use sync::{Changes, Conflict, Sync};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("git: {0}")]
    Git(String),
    #[error("{0} is read-only for now")]
    ReadOnly(&'static str),
    #[error("github: {0}")]
    Github(String),
    #[error("github: {0} changed since tmrw read it, nothing written")]
    Conflict(String),
    #[error("needs a person's approval: {0}")]
    Approval(String),
    #[error("no ticket {0}")]
    UnknownTicket(String),
}
