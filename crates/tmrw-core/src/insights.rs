//! The report of the recent sessions, as the core reaches it: the host owns the journal,
//! [`Command::Insights`](crate::Command::Insights) asks it for the page.

use futures::future::BoxFuture;

/// Writes the report of the sessions of the journal.
pub trait InsightsReport: Send + Sync {
    /// Writes the report of the sessions of the last `days` days and returns where; `None` when
    /// no session qualified.
    fn write(&self, days: u32) -> BoxFuture<'static, Result<Option<String>, String>>;
}
