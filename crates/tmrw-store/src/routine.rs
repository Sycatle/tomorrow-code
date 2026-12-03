//! The routines and the event triggers of a project, kept in the journal: each change is a new row
//! of `routine_log`, the last of which is where the routine or trigger stands. A routine can be
//! paused without being removed. Nothing is rewritten.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::{Connection, params};

use crate::{Error, connect, now_ms};

/// Created with the rest of the schema.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS routine_log (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    subject TEXT NOT NULL,
    id TEXT NOT NULL,
    op TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS routine_log_by_project ON routine_log(project, subject, id, seq);
CREATE TRIGGER IF NOT EXISTS routine_log_no_update BEFORE UPDATE ON routine_log
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS routine_log_no_delete BEFORE DELETE ON routine_log
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

/// What a row of the log is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    Routine,
    Trigger,
}

impl Subject {
    fn name(self) -> &'static str {
        match self {
            Self::Routine => "routine",
            Self::Trigger => "trigger",
        }
    }
}

/// A routine or a trigger as the log leaves it: its body (JSON) and whether it is paused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub id: String,
    pub body: String,
    pub paused: bool,
}

/// The routines and triggers of the projects, written to the journal.
pub struct RoutineLog {
    conn: Connection,
}

impl RoutineLog {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self {
            conn: connect(path.as_ref())?,
        })
    }

    fn append(
        &self,
        project: &str,
        subject: Subject,
        id: &str,
        op: &str,
        body: &str,
    ) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO routine_log (project, subject, id, op, body, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![project, subject.name(), id, op, body, now_ms()],
        )?;
        Ok(())
    }

    /// Stores `body` as the current version of `id`; it keeps the pause it had.
    pub fn put(&self, project: &str, subject: Subject, id: &str, body: &str) -> Result<(), Error> {
        self.append(project, subject, id, "put", body)
    }

    pub fn remove(&self, project: &str, subject: Subject, id: &str) -> Result<(), Error> {
        self.append(project, subject, id, "remove", "")
    }

    pub fn pause(
        &self,
        project: &str,
        subject: Subject,
        id: &str,
        paused: bool,
    ) -> Result<(), Error> {
        self.append(
            project,
            subject,
            id,
            if paused { "pause" } else { "resume" },
            "",
        )
    }

    /// What stands now for the project: the removed are gone, a pause holds until a resume.
    pub fn current(&self, project: &str, subject: Subject) -> Result<Vec<Stored>, Error> {
        let mut statement = self.conn.prepare(
            "SELECT id, op, body FROM routine_log WHERE project = ?1 AND subject = ?2 ORDER BY seq",
        )?;
        let rows = statement.query_map(params![project, subject.name()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut stored = BTreeMap::new();
        for row in rows {
            let (id, op, body) = row?;
            match op.as_str() {
                "put" => {
                    let paused = stored.get(&id).is_some_and(|s: &Stored| s.paused);
                    stored.insert(id.clone(), Stored { id, body, paused });
                }
                "remove" => {
                    stored.remove(&id);
                }
                "pause" | "resume" => {
                    if let Some(entry) = stored.get_mut(&id) {
                        entry.paused = op == "pause";
                    }
                }
                _ => {}
            }
        }
        Ok(stored.into_values().collect())
    }
}
