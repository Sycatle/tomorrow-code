//! `stagnations`: the thresholds of stagnation a session reached, each followed by a reminder to
//! replan (decision « stagnation » of the P3-6 framing). `signal` names it, `stuck` holds it whole.

use rusqlite::{Connection, params};
use tmrw_core::Stuck;

use crate::{Error, Journal, now_ms};

/// Created with the rest of the schema, version 18.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS stagnations (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    signal TEXT NOT NULL,
    steps INTEGER NOT NULL,
    stuck TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS stagnations_by_session ON stagnations(session_id, seq);
CREATE TRIGGER IF NOT EXISTS stagnations_no_update BEFORE UPDATE ON stagnations
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS stagnations_no_delete BEFORE DELETE ON stagnations
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

impl Journal {
    /// Records that `session_id` was stuck.
    pub fn record_stagnation(&self, session_id: &str, stuck: &Stuck) -> Result<(), Error> {
        insert_stagnation(&self.conn, session_id, stuck)
    }

    /// The thresholds of stagnation a session reached, oldest first. A row this version does not
    /// read (a signal of a later one) is left out.
    pub fn stagnations(&self, session_id: &str) -> Result<Vec<Stuck>, Error> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT stuck FROM stagnations WHERE session_id = ?1 ORDER BY seq")?;
        let rows = statement.query_map([session_id], |row| row.get::<_, String>(0))?;
        let mut found = Vec::new();
        for row in rows {
            if let Ok(stuck) = serde_json::from_str(&row?) {
                found.push(stuck);
            }
        }
        Ok(found)
    }
}

/// Inserts a stagnation: what [`Journal::record_stagnation`] and the writer thread both do.
pub(crate) fn insert_stagnation(
    conn: &Connection,
    session_id: &str,
    stuck: &Stuck,
) -> Result<(), Error> {
    let value = serde_json::to_value(stuck).expect("a stagnation is plain data");
    conn.prepare_cached(
        "INSERT INTO stagnations (session_id, signal, steps, stuck, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        session_id,
        value["signal"].as_str().unwrap_or_default(),
        stuck.steps,
        crate::capped(value.to_string()),
        now_ms()
    ])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use tmrw_core::StagnationSignal;

    use super::*;

    #[test]
    fn a_stagnation_is_kept_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.db")).unwrap();
        let stuck = Stuck {
            signal: StagnationSignal::RepeatedCalls {
                tool: "Bash".into(),
            },
            steps: 3,
        };
        journal.record_stagnation("s", &stuck).unwrap();
        assert_eq!(journal.stagnations("s").unwrap(), vec![stuck]);
        assert!(journal.stagnations("other").unwrap().is_empty());
    }
}
