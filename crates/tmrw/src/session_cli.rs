//! `tmrw session list` and `tmrw session delete`: the sessions of the journal.

use std::io::Write;
use std::path::Path;

use tmrw_store::Journal;

use crate::cli::SessionCommand;

/// Runs `command` on the journal at `journal`.
///
/// # Errors
/// The journal cannot be read, or the session to delete is unknown.
pub fn run(
    command: &SessionCommand,
    cwd: &Path,
    journal: &Path,
    out: &mut impl Write,
) -> Result<(), String> {
    let journal = Journal::open(journal).map_err(|error| error.to_string())?;
    match command {
        SessionCommand::List { max_count } => {
            let cwd = cwd.to_string_lossy();
            let sessions = journal
                .recent_sessions(&cwd, *max_count)
                .map_err(|error| error.to_string())?;
            for session in sessions {
                let title = session
                    .custom_title
                    .or(session.ai_title)
                    .unwrap_or_else(|| session.opening.first().cloned().unwrap_or_default());
                writeln!(
                    out,
                    "{}\t{}\t{}",
                    session.id,
                    session.last_message_ms,
                    title.replace('\n', " ")
                )
                .map_err(|error| error.to_string())?;
            }
            Ok(())
        }
        SessionCommand::Delete { session } => match journal.delete_session(session) {
            Ok(true) => writeln!(out, "Deleted {session}").map_err(|error| error.to_string()),
            Ok(false) => Err(format!("no session {session}")),
            Err(error) => Err(error.to_string()),
        },
    }
}
