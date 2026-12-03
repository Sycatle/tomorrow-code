//! The inbox of the decisions that wait for a person (ADR 0009): each change of a decision is a
//! new row of `decisions`, the last of which is where it stands. Parked, settled, applied or
//! cancelled, nothing is rewritten. Every read is paged and bounded.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tmrw_core::{InboxEntry, InboxPage, SessionId};

use crate::{Error, Journal};

/// Created with the rest of the schema, version 16.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS decisions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    project TEXT NOT NULL,
    kind TEXT NOT NULL,
    question TEXT NOT NULL,
    recommendation TEXT,
    reversible INTEGER NOT NULL,
    due_at INTEGER,
    state TEXT NOT NULL,
    answer TEXT,
    settled_by TEXT,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS decisions_by_id ON decisions(id, seq);
CREATE INDEX IF NOT EXISTS decisions_by_state ON decisions(state, seq);
CREATE INDEX IF NOT EXISTS decisions_by_session ON decisions(session_id, state);
CREATE INDEX IF NOT EXISTS decisions_due ON decisions(due_at)
    WHERE state = 'pending' AND due_at IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS decisions_no_update BEFORE UPDATE ON decisions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS decisions_no_delete BEFORE DELETE ON decisions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

/// The most rows one read returns, whatever the caller asks.
const MAX_PAGE: usize = 1000;

const COLUMNS: &str = "d.seq, d.id, d.session_id, d.project, d.kind, d.question, d.recommendation,
    d.reversible, d.due_at, d.state, d.answer, d.settled_by, d.created_at, d.updated_at";

/// The row is the last version of its decision.
const LATEST: &str =
    "NOT EXISTS (SELECT 1 FROM decisions later WHERE later.id = d.id AND later.seq > d.seq)";

/// Inserts a version of a decision: what [`Journal::record_inbox`] and the writer thread both do.
pub(crate) fn insert_inbox(conn: &Connection, entry: &InboxEntry) -> Result<(), Error> {
    conn.prepare_cached(
        "INSERT INTO decisions (id, session_id, project, kind, question, recommendation,
             reversible, due_at, state, answer, settled_by, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )?
    .execute(params![
        entry.id,
        entry.session.0,
        entry.project,
        entry.kind.as_str(),
        entry.question.to_string(),
        entry.recommendation.as_ref().map(Value::to_string),
        entry.reversible,
        entry.due_at,
        entry.state.as_str(),
        entry.answer.as_ref().map(Value::to_string),
        entry.settled_by.map(|by| by.as_str()),
        entry.created_at,
        entry.updated_at,
    ])?;
    Ok(())
}

impl Journal {
    /// Records a version of a decision of the inbox.
    pub fn record_inbox(&self, entry: &InboxEntry) -> Result<(), Error> {
        insert_inbox(&self.conn, entry)
    }

    /// The decision `id` as it stands. One this version does not read (a kind of a later one) is
    /// `None`.
    pub fn inbox_entry(&self, id: &str) -> Result<Option<InboxEntry>, Error> {
        let found = self
            .conn
            .prepare_cached(&format!(
                "SELECT {COLUMNS} FROM decisions d WHERE d.id = ?1 ORDER BY d.seq DESC LIMIT 1"
            ))?
            .query_row([id], entry_of)
            .optional()?;
        Ok(found.and_then(|(_, entry)| entry))
    }

    /// At most `limit` decisions that wait, oldest first, after the cursor `after` (0 from the
    /// first).
    pub fn inbox_pending(&self, after: u64, limit: usize) -> Result<InboxPage, Error> {
        let limit = limit.clamp(1, MAX_PAGE);
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM decisions d
             WHERE d.state = 'pending' AND d.seq > ?1 AND {LATEST}
             ORDER BY d.seq LIMIT ?2"
        ))?;
        let rows = statement.query_map(
            params![i64::try_from(after).unwrap_or(i64::MAX), limit as i64],
            entry_of,
        )?;
        let (mut entries, mut last, mut read) = (Vec::new(), after, 0);
        for row in rows {
            let (seq, entry) = row?;
            read += 1;
            last = seq;
            entries.extend(entry);
        }
        Ok(InboxPage {
            entries,
            next: (read == limit).then_some(last),
        })
    }

    /// The decisions of `session` that wait, oldest first.
    pub fn inbox_pending_of(&self, session: &str) -> Result<Vec<InboxEntry>, Error> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM decisions d
             WHERE d.session_id = ?1 AND d.state = 'pending' AND {LATEST}
             ORDER BY d.seq LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![session, MAX_PAGE as i64], entry_of)?;
        latest(rows)
    }

    /// At most `limit` decisions that wait and are due at `now` or before, the earliest due first.
    pub fn inbox_due(&self, now: i64, limit: usize) -> Result<Vec<InboxEntry>, Error> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM decisions d
             WHERE d.state = 'pending' AND d.due_at IS NOT NULL AND d.due_at <= ?1 AND {LATEST}
             ORDER BY d.due_at, d.seq LIMIT ?2"
        ))?;
        let limit = limit.clamp(1, MAX_PAGE);
        let rows = statement.query_map(params![now, limit as i64], entry_of)?;
        latest(rows)
    }
}

fn latest(
    rows: impl Iterator<Item = rusqlite::Result<(u64, Option<InboxEntry>)>>,
) -> Result<Vec<InboxEntry>, Error> {
    let mut entries = Vec::new();
    for row in rows {
        entries.extend(row?.1);
    }
    Ok(entries)
}

/// A row with its number; the entry is `None` when it holds a kind, a state or a JSON this
/// version does not read.
fn entry_of(row: &Row<'_>) -> rusqlite::Result<(u64, Option<InboxEntry>)> {
    let seq = u64::try_from(row.get::<_, i64>(0)?).unwrap_or_default();
    let json = |at| -> rusqlite::Result<Option<Value>> {
        Ok(row
            .get::<_, Option<String>>(at)?
            .and_then(|text| serde_json::from_str(&text).ok()))
    };
    let (Some(kind), Some(question), Some(state)) = (
        named(&row.get::<_, String>(4)?),
        json(5)?,
        named(&row.get::<_, String>(9)?),
    ) else {
        return Ok((seq, None));
    };
    let settled_by = row.get::<_, Option<String>>(11)?.and_then(|by| named(&by));
    Ok((
        seq,
        Some(InboxEntry {
            id: row.get(1)?,
            session: SessionId(row.get(2)?),
            project: row.get(3)?,
            kind,
            question,
            recommendation: json(6)?,
            reversible: row.get(7)?,
            due_at: row.get(8)?,
            state,
            answer: json(10)?,
            settled_by,
            created_at: row.get(12)?,
            updated_at: row.get(13)?,
        }),
    ))
}

/// A unit variant by its name on the wire.
fn named<T: DeserializeOwned>(name: &str) -> Option<T> {
    serde_json::from_value(Value::String(name.to_owned())).ok()
}
