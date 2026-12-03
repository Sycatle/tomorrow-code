//! What the Router learns from (ADR 0014): `step_outcomes`, how each step of a session ended, after
//! the messages it had committed; `route_decisions`, the decisions of the Router with their
//! calculation; `route_cells`, the successes and failures of each (type of step, model, effort).
//!
//! The cells are kept for good, out of any purge of the outcomes: each outcome writes a new row of
//! its cell, the sum of the last one and what it adds, and the last row of a cell is its count.

use rusqlite::{Connection, params};
use tmrw_core::{CellTally, RouteCell, RouteDecision, StepOutcome};

use crate::{Error, Journal, inherited, now_ms};

/// Created with the rest of the schema, version 17.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS step_outcomes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    after_messages INTEGER NOT NULL,
    step TEXT NOT NULL,
    model TEXT NOT NULL,
    effort TEXT,
    outcome TEXT NOT NULL,
    calls INTEGER NOT NULL,
    decision_id INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS step_outcomes_by_session ON step_outcomes(session_id, seq);
CREATE TRIGGER IF NOT EXISTS step_outcomes_no_update BEFORE UPDATE ON step_outcomes
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS step_outcomes_no_delete BEFORE DELETE ON step_outcomes
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS route_decisions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    decision TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS route_decisions_by_session ON route_decisions(session_id, seq);
CREATE TRIGGER IF NOT EXISTS route_decisions_no_update BEFORE UPDATE ON route_decisions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS route_decisions_no_delete BEFORE DELETE ON route_decisions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS route_cells (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    step TEXT NOT NULL,
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    successes INTEGER NOT NULL,
    failures INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS route_cells_by_cell ON route_cells(step, model, effort, seq);
CREATE TRIGGER IF NOT EXISTS route_cells_no_update BEFORE UPDATE ON route_cells
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS route_cells_no_delete BEFORE DELETE ON route_cells
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS memory_writes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    file TEXT NOT NULL,
    motif TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS memory_writes_by_session ON memory_writes(session_id, seq);
CREATE TRIGGER IF NOT EXISTS memory_writes_no_update BEFORE UPDATE ON memory_writes
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS memory_writes_no_delete BEFORE DELETE ON memory_writes
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

/// The cells one read returns at most.
const MAX_CELLS: i64 = 10_000;

impl Journal {
    /// Records how a step of `session_id` ended, and counts it in its cell.
    pub fn record_step_outcome(
        &self,
        session_id: &str,
        outcome: &StepOutcome,
    ) -> Result<(), Error> {
        insert_step_outcome(&self.conn, session_id, outcome)
    }

    /// The outcomes of the steps of a session, oldest first. A row this version does not read
    /// (a type of step or an end of a later one) is left out.
    pub fn step_outcomes(&self, session_id: &str) -> Result<Vec<StepOutcome>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT step, model, effort, outcome, calls, decision_id FROM step_outcomes
             WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map([session_id], |row| {
            Ok(serde_json::json!({
                "cell": {
                    "step": row.get::<_, String>(0)?,
                    "model": row.get::<_, String>(1)?,
                    "effort": row.get::<_, Option<String>>(2)?,
                },
                "end": row.get::<_, String>(3)?,
                "calls": row.get::<_, i64>(4)?,
                "decision": row.get::<_, Option<i64>>(5)?,
            }))
        })?;
        let mut outcomes = Vec::new();
        for row in rows {
            if let Ok(outcome) = serde_json::from_value(row?) {
                outcomes.push(outcome);
            }
        }
        Ok(outcomes)
    }

    /// Records a decision of the Router, and returns its number.
    pub fn record_route_decision(
        &self,
        session_id: &str,
        decision: &RouteDecision,
    ) -> Result<u64, Error> {
        insert_route_decision(&self.conn, session_id, decision)?;
        Ok(u64::try_from(self.conn.last_insert_rowid()).unwrap_or_default())
    }

    /// The decisions of the Router in a session with their numbers, oldest first. A row this
    /// version does not read is left out.
    pub fn route_decisions(&self, session_id: &str) -> Result<Vec<(u64, RouteDecision)>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT seq, decision FROM route_decisions WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map([session_id], |row| {
            Ok((
                u64::try_from(row.get::<_, i64>(0)?).unwrap_or_default(),
                row.get::<_, String>(1)?,
            ))
        })?;
        let mut decisions = Vec::new();
        for row in rows {
            let (id, json) = row?;
            if let Ok(decision) = serde_json::from_str(&json) {
                decisions.push((id, decision));
            }
        }
        Ok(decisions)
    }

    /// The count of every cell, from its last row. A cell this version does not read is left
    /// out.
    pub fn route_cells(&self) -> Result<Vec<CellTally>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT c.step, c.model, c.effort, c.successes, c.failures FROM route_cells c
             WHERE c.seq IN (SELECT MAX(seq) FROM route_cells GROUP BY step, model, effort)
             ORDER BY c.step, c.model, c.effort LIMIT ?1",
        )?;
        let rows = statement.query_map([MAX_CELLS], |row| {
            let effort: String = row.get(2)?;
            Ok((
                serde_json::json!({
                    "step": row.get::<_, String>(0)?,
                    "model": row.get::<_, String>(1)?,
                    "effort": (!effort.is_empty()).then_some(effort),
                }),
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?;
        let mut cells = Vec::new();
        for row in rows {
            let (cell, successes, failures) = row?;
            if let Ok(cell) = serde_json::from_value::<RouteCell>(cell) {
                cells.push(CellTally {
                    cell,
                    successes: u64::try_from(successes).unwrap_or(0),
                    failures: u64::try_from(failures).unwrap_or(0),
                });
            }
        }
        Ok(cells)
    }
}

/// Inserts an outcome after the messages `session_id` has committed, and the new count of its
/// cell: what [`Journal::record_step_outcome`] and the writer thread both do.
/// One row for a file the post-mortem of a PR wrote in the project memory.
pub(crate) fn insert_memory_write(
    conn: &Connection,
    session_id: &str,
    file: &str,
    motif: &str,
) -> Result<(), Error> {
    conn.prepare_cached(
        "INSERT INTO memory_writes (session_id, file, motif, created_at) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![session_id, file, motif, now_ms()])?;
    Ok(())
}

impl Journal {
    /// The files the post-mortems wrote in the memory, newest first: `(file, motif)`, `limit` at most.
    pub fn memory_writes(&self, limit: i64) -> Result<Vec<(String, String)>, Error> {
        let mut statement = self
            .conn
            .prepare_cached("SELECT file, motif FROM memory_writes ORDER BY seq DESC LIMIT ?1")?;
        let rows = statement.query_map([limit], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

pub(crate) fn insert_step_outcome(
    conn: &Connection,
    session_id: &str,
    outcome: &StepOutcome,
) -> Result<(), Error> {
    let cell = &outcome.cell;
    let effort = cell
        .effort
        .and_then(|effort| serde_json::to_value(effort).ok())
        .and_then(|effort| effort.as_str().map(str::to_owned));
    let now = now_ms();
    conn.prepare_cached(
        "INSERT INTO step_outcomes (session_id, after_messages, step, model, effort, outcome,
             calls, decision_id, created_at)
         VALUES (?1, (SELECT COUNT(*) FROM messages WHERE session_id = ?1) + ?9, ?2, ?3, ?4, ?5,
                 ?6, ?7, ?8)",
    )?
    .execute(params![
        session_id,
        cell.step.as_str(),
        cell.model,
        effort,
        outcome.end.as_str(),
        outcome.calls,
        outcome.decision.and_then(|id| i64::try_from(id).ok()),
        now,
        inherited(conn, session_id)?
    ])?;
    let (successes, failures) = outcome.end.tally();
    // A cell with no effort is keyed by the empty text, for the rows of a cell to group.
    conn.prepare_cached(
        "INSERT INTO route_cells (step, model, effort, successes, failures, created_at)
         SELECT ?1, ?2, ?3, MAX(COALESCE(last.successes, 0) + ?4, 0),
                MAX(COALESCE(last.failures, 0) + ?5, 0), ?6
         FROM (SELECT 1) LEFT JOIN (SELECT successes, failures FROM route_cells
                                    WHERE step = ?1 AND model = ?2 AND effort = ?3
                                    ORDER BY seq DESC LIMIT 1) last ON 1",
    )?
    .execute(params![
        cell.step.as_str(),
        cell.model,
        effort.unwrap_or_default(),
        successes,
        failures,
        now
    ])?;
    Ok(())
}

/// Inserts a decision of the Router: what [`Journal::record_route_decision`] and the writer
/// thread both do.
pub(crate) fn insert_route_decision(
    conn: &Connection,
    session_id: &str,
    decision: &RouteDecision,
) -> Result<(), Error> {
    conn.prepare_cached(
        "INSERT INTO route_decisions (session_id, decision, created_at) VALUES (?1, ?2, ?3)",
    )?
    .execute(params![
        session_id,
        crate::capped(
            serde_json::to_string(decision).expect("a decision of the Router is plain data"),
        ),
        now_ms()
    ])?;
    Ok(())
}
