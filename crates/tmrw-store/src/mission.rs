//! The criteria registry and the ledger of a mission (P4-1): what must hold for the mission to be
//! done, and what the engine and the executants learned on the way. Rows are only inserted; a
//! criterion is the rows of its changes, the last of which says whether it passes. The projection
//! is what a fresh session receives as a message after the prefix, which is the reset at the
//! milestone. No model is called here.

use std::fmt::Write as _;
use std::path::Path;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::{Error, connect, now_ms};

/// Created with the rest of the schema, version 20.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mission_criteria (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    mission TEXT NOT NULL,
    criterion_id TEXT NOT NULL,
    text TEXT NOT NULL,
    proof_command TEXT,
    passes INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS mission_criteria_by_mission ON mission_criteria(mission, criterion_id, seq);
CREATE TRIGGER IF NOT EXISTS mission_criteria_no_update BEFORE UPDATE ON mission_criteria
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS mission_criteria_no_delete BEFORE DELETE ON mission_criteria
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS mission_ledger (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    mission TEXT NOT NULL,
    kind TEXT NOT NULL,
    text TEXT NOT NULL,
    source TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS mission_ledger_by_mission ON mission_ledger(mission, seq);
CREATE TRIGGER IF NOT EXISTS mission_ledger_no_update BEFORE UPDATE ON mission_ledger
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS mission_ledger_no_delete BEFORE DELETE ON mission_ledger
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

/// The entries of a ledger one projection carries, at most: the message stays bounded.
const MAX_PROJECTED: i64 = 200;

/// One criterion of the registry. `passes` turns true by the proof command exiting 0, or by the
/// cold reviewer's verdict when there is no command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Criterion {
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_command: Option<String>,
    #[serde(default)]
    pub passes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerKind {
    Fact,
    Decision,
    DeadEnd,
}

impl LedgerKind {
    fn name(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Decision => "decision",
            Self::DeadEnd => "dead_end",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "fact" => Self::Fact,
            "decision" => Self::Decision,
            "dead_end" => Self::DeadEnd,
            _ => return None,
        })
    }

    fn title(self) -> &'static str {
        match self {
            Self::Fact => "Facts",
            Self::Decision => "Decisions",
            Self::DeadEnd => "Dead ends",
        }
    }
}

/// An entry of the ledger and who wrote it: `engine`, or the session of the executant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    pub kind: LedgerKind,
    pub text: String,
    pub source: String,
}

/// The structured report an executant ends its session with (the schema of its StructuredOutput).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissionReport {
    #[serde(default)]
    pub facts: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    #[serde(default)]
    pub dead_ends: Vec<String>,
}

/// The criteria registry and the ledger of the missions of a journal.
pub struct MissionLedger {
    conn: Connection,
}

impl MissionLedger {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self {
            conn: connect(path.as_ref())?,
        })
    }

    /// Sets a criterion: a new one, or a new version of the one with the same id.
    pub fn set_criterion(&self, mission: &str, criterion: &Criterion) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO mission_criteria
                 (mission, criterion_id, text, proof_command, passes, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                mission,
                criterion.id,
                criterion.text,
                criterion.proof_command,
                criterion.passes,
                now_ms()
            ],
        )?;
        Ok(())
    }

    /// Records the outcome of a proof: the command at 0, or the reviewer's verdict.
    pub fn record_proof(&self, mission: &str, id: &str, passes: bool) -> Result<(), Error> {
        let Some(mut criterion) = self.criteria(mission)?.into_iter().find(|c| c.id == id) else {
            return Ok(());
        };
        if criterion.passes != passes {
            criterion.passes = passes;
            self.set_criterion(mission, &criterion)?;
        }
        Ok(())
    }

    /// The criteria as they stand, in the order they were first set.
    pub fn criteria(&self, mission: &str) -> Result<Vec<Criterion>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT c.criterion_id, c.text, c.proof_command, c.passes FROM mission_criteria c
             WHERE c.mission = ?1 AND NOT EXISTS (SELECT 1 FROM mission_criteria later
                 WHERE later.mission = c.mission AND later.criterion_id = c.criterion_id
                   AND later.seq > c.seq)
             ORDER BY (SELECT MIN(first.seq) FROM mission_criteria first
                 WHERE first.mission = c.mission AND first.criterion_id = c.criterion_id)",
        )?;
        let rows = statement.query_map([mission], |row| {
            Ok(Criterion {
                id: row.get(0)?,
                text: row.get(1)?,
                proof_command: row.get(2)?,
                passes: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// True when the mission has criteria and every one passes.
    pub fn is_done(&self, mission: &str) -> Result<bool, Error> {
        let criteria = self.criteria(mission)?;
        Ok(!criteria.is_empty() && criteria.iter().all(|c| c.passes))
    }

    /// Adds an entry to the ledger.
    pub fn append(&self, mission: &str, entry: &LedgerEntry) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO mission_ledger (mission, kind, text, source, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                mission,
                entry.kind.name(),
                entry.text,
                entry.source,
                now_ms()
            ],
        )?;
        Ok(())
    }

    /// A mechanical fact the engine wrote itself: a merged PR, a proof, a verdict, a choice.
    pub fn engine_fact(&self, mission: &str, text: &str) -> Result<(), Error> {
        self.append(
            mission,
            &LedgerEntry {
                kind: LedgerKind::Fact,
                text: text.to_string(),
                source: "engine".into(),
            },
        )
    }

    /// Files the report of an executant session in the ledger, and returns how many entries.
    pub fn file_report(
        &self,
        mission: &str,
        session_id: &str,
        report: &MissionReport,
    ) -> Result<usize, Error> {
        let groups = [
            (LedgerKind::Fact, &report.facts),
            (LedgerKind::Decision, &report.decisions),
            (LedgerKind::DeadEnd, &report.dead_ends),
        ];
        let mut count = 0;
        for (kind, texts) in groups {
            for text in texts {
                let entry = LedgerEntry {
                    kind,
                    text: text.clone(),
                    source: session_id.to_string(),
                };
                self.append(mission, &entry)?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// The last entries of the ledger, oldest first.
    pub fn entries(&self, mission: &str) -> Result<Vec<LedgerEntry>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT kind, text, source FROM (
                 SELECT seq, kind, text, source FROM mission_ledger WHERE mission = ?1
                 ORDER BY seq DESC LIMIT ?2) ORDER BY seq",
        )?;
        let rows = statement.query_map(params![mission, MAX_PROJECTED], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut entries = Vec::new();
        for row in rows {
            let (kind, text, source) = row?;
            // An entry of a later version (a kind this one does not know) is left out.
            if let Some(kind) = LedgerKind::parse(&kind) {
                entries.push(LedgerEntry { kind, text, source });
            }
        }
        Ok(entries)
    }

    /// The Markdown of the registry and the ledger: the message a fresh session receives after
    /// the prefix, and what an export writes.
    pub fn markdown(&self, mission: &str) -> Result<String, Error> {
        let mut out = format!("# Mission {mission}\n\n## Criteria\n");
        for criterion in self.criteria(mission)? {
            let mark = if criterion.passes { 'x' } else { ' ' };
            let _ = write!(out, "- [{mark}] {} ({})", criterion.text, criterion.id);
            if let Some(command) = &criterion.proof_command {
                let _ = write!(out, ": `{command}`");
            }
            out.push('\n');
        }
        let entries = self.entries(mission)?;
        for kind in [LedgerKind::Fact, LedgerKind::Decision, LedgerKind::DeadEnd] {
            let mut texts = entries.iter().filter(|e| e.kind == kind).peekable();
            if texts.peek().is_none() {
                continue;
            }
            let _ = write!(out, "\n## {}\n", kind.title());
            for entry in texts {
                let _ = writeln!(out, "- {} ({})", entry.text, entry.source);
            }
        }
        Ok(out)
    }
}
