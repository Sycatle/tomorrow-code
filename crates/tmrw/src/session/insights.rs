//! `Command::Insights`: the report of the recent sessions, written from the journal.

use std::path::PathBuf;

use futures::future::BoxFuture;
use tmrw_store::Journal;

/// The journal the report reads.
pub(crate) struct JournalReport {
    journal: PathBuf,
}

impl JournalReport {
    pub(crate) fn new(journal: PathBuf) -> Self {
        Self { journal }
    }
}

impl tmrw_core::InsightsReport for JournalReport {
    fn write(&self, days: u32) -> BoxFuture<'static, Result<Option<String>, String>> {
        let journal = self.journal.clone();
        Box::pin(async move {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(0));
            let since = now - i64::from(days) * 86_400_000;
            let journal = Journal::open(&journal)
                .map_err(|error| format!("cannot open the journal: {error}"))?;
            let sessions = journal
                .insights(since, 500, 0)
                .map_err(|error| format!("cannot read the journal: {error}"))?;
            let Some(page) = tmrw_store::insights_html(&sessions, days) else {
                return Ok(None);
            };
            let path =
                std::env::temp_dir().join(format!("tmrw-insights-{}.html", std::process::id()));
            std::fs::write(&path, page)
                .map_err(|error| format!("cannot write the report: {error}"))?;
            Ok(Some(path.display().to_string()))
        })
    }
}
