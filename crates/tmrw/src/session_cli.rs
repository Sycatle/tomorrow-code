//! `tmrw session list` and `tmrw session delete`: the sessions of the journal.

use std::io::Write;
use std::path::Path;

use tmrw_store::Journal;

use crate::cli::{DbCommand, SessionCommand};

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
        SessionCommand::Delete { session } => {
            let id = resolve(&journal, session)?;
            journal
                .delete_session(&id)
                .map_err(|error| error.to_string())?;
            writeln!(out, "Deleted {id}").map_err(|error| error.to_string())
        }
        SessionCommand::Archive { session } => archive(&journal, session, true, out),
        SessionCommand::Unarchive { session } => archive(&journal, session, false, out),
    }
}

fn resolve(journal: &Journal, term: &str) -> Result<String, String> {
    journal
        .resolve_session(term)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("no session {term}"))
}

fn archive(
    journal: &Journal,
    term: &str,
    archive: bool,
    out: &mut impl Write,
) -> Result<(), String> {
    let id = resolve(journal, term)?;
    journal
        .archive_session(&id, archive)
        .map_err(|error| error.to_string())?;
    let verb = if archive { "Archived" } else { "Unarchived" };
    writeln!(out, "{verb} {id}").map_err(|error| error.to_string())
}

/// Runs `command` on the journal at `journal`.
///
/// # Errors
/// The journal cannot be read or written.
pub fn run_db(command: &DbCommand, journal: &Path, out: &mut impl Write) -> Result<(), String> {
    let (older_than_days, dry_run) = match command {
        DbCommand::Path => {
            return writeln!(out, "{}", journal.display()).map_err(|e| e.to_string());
        }
        DbCommand::Query { sql } => return query(journal, sql, out),
        DbCommand::Prune {
            older_than_days,
            dry_run,
        } => (older_than_days, dry_run),
    };
    let journal = Journal::open(journal).map_err(|error| error.to_string())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64);
    let before = now - i64::from(*older_than_days) * 86_400_000;
    let line = if *dry_run {
        let count = journal
            .sessions_older_than(before)
            .map_err(|error| error.to_string())?;
        format!("{count} sessions would be erased")
    } else {
        let count = journal
            .prune_sessions(before)
            .map_err(|error| error.to_string())?;
        journal.vacuum().map_err(|error| error.to_string())?;
        format!("Erased {count} sessions")
    };
    writeln!(out, "{line}").map_err(|error| error.to_string())
}

fn query(journal: &Path, sql: &str, out: &mut impl Write) -> Result<(), String> {
    let db =
        rusqlite::Connection::open_with_flags(journal, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|error| error.to_string())?;
    let mut statement = db.prepare(sql).map_err(|error| error.to_string())?;
    let columns = statement.column_count();
    let mut rows = statement.query([]).map_err(|error| error.to_string())?;
    while let Some(row) = rows.next().map_err(|error| error.to_string())? {
        let cells: Vec<String> = (0..columns)
            .map(|i| match row.get_ref(i) {
                Ok(rusqlite::types::ValueRef::Null) | Err(_) => "NULL".to_owned(),
                Ok(rusqlite::types::ValueRef::Integer(n)) => n.to_string(),
                Ok(rusqlite::types::ValueRef::Real(n)) => n.to_string(),
                Ok(rusqlite::types::ValueRef::Text(t)) => String::from_utf8_lossy(t).into_owned(),
                Ok(rusqlite::types::ValueRef::Blob(b)) => format!("<{} bytes>", b.len()),
            })
            .collect();
        writeln!(out, "{}", cells.join("\t")).map_err(|error| error.to_string())?;
    }
    Ok(())
}
