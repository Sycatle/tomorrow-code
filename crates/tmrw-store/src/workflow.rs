//! `workflow_calls`: the `agent()` calls of a workflow run, by position, so that a later run of
//! the same session resumes from them (P4-4e). `outcome` holds the result or the error as JSON.

use rusqlite::params;
use tmrw_core::{CallStatus, RecordedCall};

use crate::{Error, Journal, now_ms};

/// Created with the rest of the schema.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS workflow_calls (
    run_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    session_id TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    status TEXT NOT NULL,
    outcome TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, position)
);
CREATE TABLE IF NOT EXISTS workflow_runs (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    running INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS workflow_runs_by_run ON workflow_runs(session_id, run_id, seq);
CREATE INDEX IF NOT EXISTS workflow_calls_by_session ON workflow_calls(session_id, run_id);
CREATE TRIGGER IF NOT EXISTS workflow_calls_no_update BEFORE UPDATE ON workflow_calls
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS workflow_calls_no_delete BEFORE DELETE ON workflow_calls
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

impl Journal {
    /// Keeps one `agent()` call of the run `run_id` of `session_id`.
    pub fn record_workflow_call(
        &self,
        session_id: &str,
        run_id: &str,
        call: &RecordedCall,
    ) -> Result<(), Error> {
        let status = serde_json::to_value(call.status).expect("a status is plain data");
        self.conn
            .prepare_cached(
                "INSERT INTO workflow_calls
                 (run_id, position, session_id, fingerprint, status, outcome, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?
            .execute(params![
                run_id,
                call.position,
                session_id,
                call.fingerprint,
                status.as_str().unwrap_or_default(),
                crate::capped(call.outcome.to_string()),
                now_ms()
            ])?;
        Ok(())
    }

    /// The calls of `run_id`, by position, when it belongs to `session_id`: a run of another
    /// session is never resumed.
    pub fn workflow_calls(
        &self,
        session_id: &str,
        run_id: &str,
    ) -> Result<Vec<RecordedCall>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT position, fingerprint, status, outcome FROM workflow_calls
             WHERE session_id = ?1 AND run_id = ?2 ORDER BY position",
        )?;
        let rows = statement.query_map(params![session_id, run_id], |row| {
            Ok((
                row.get::<_, u32>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut calls = Vec::new();
        for row in rows {
            let (position, fingerprint, status, outcome) = row?;
            let status: Option<CallStatus> =
                serde_json::from_value(serde_json::Value::String(status)).ok();
            if let (Some(status), Ok(outcome)) = (status, serde_json::from_str(&outcome)) {
                calls.push(RecordedCall {
                    position,
                    fingerprint,
                    status,
                    outcome,
                });
            }
        }
        Ok(calls)
    }

    /// Notes that the run `run_id` starts (`running`) or has stopped, whatever the cause.
    pub fn mark_workflow_run(
        &self,
        session_id: &str,
        run_id: &str,
        running: bool,
    ) -> Result<(), Error> {
        self.conn
            .prepare_cached(
                "INSERT INTO workflow_runs (run_id, session_id, running, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![run_id, session_id, running, now_ms()])?;
        Ok(())
    }

    /// Whether the run is stopped: its last mark says so, or it was never marked.
    pub fn workflow_run_stopped(&self, session_id: &str, run_id: &str) -> Result<bool, Error> {
        let running: Option<bool> = self
            .conn
            .prepare_cached(
                "SELECT running FROM workflow_runs WHERE session_id = ?1 AND run_id = ?2
                 ORDER BY seq DESC LIMIT 1",
            )?
            .query_row(params![session_id, run_id], |row| row.get(0))
            .ok();
        Ok(!running.unwrap_or(false))
    }

    /// The calls of `run_id` to resume from, once the run is stopped.
    ///
    /// # Errors
    /// The run is still running, or the journal cannot be read.
    pub fn resumable_workflow_calls(
        &self,
        session_id: &str,
        run_id: &str,
    ) -> Result<Vec<RecordedCall>, String> {
        if !self
            .workflow_run_stopped(session_id, run_id)
            .map_err(|e| e.to_string())?
        {
            return Err(format!(
                "run {run_id} is still running: stop it before resuming"
            ));
        }
        self.workflow_calls(session_id, run_id)
            .map_err(|e| e.to_string())
    }
}
