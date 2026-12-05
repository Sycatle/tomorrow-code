//! The journal of the work (ADR 0009, amended on 2026-12-03): what tmrw saw of the tickets of a
//! source, which session worked on which ticket, and what each call to the model cost.
//!
//! The source of tickets is the truth: a row of `ticket_observations` is one change seen at a
//! synchronisation, never a copy that tmrw edits. The last row of a ticket is its state as last
//! seen; the rows before it give the pace, the digest since an instant and the two sides of a
//! conflict. Every read is paged and bounded.

use rusqlite::{Row, params, params_from_iter};
use tmrw_core::ContextParts;
use tmrw_provider::Usage;

use crate::{Error, Journal, now_ms};

/// Created with the rest of the schema, version 15.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS ticket_observations (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    source TEXT NOT NULL,
    reference TEXT NOT NULL,
    title TEXT NOT NULL,
    state TEXT NOT NULL,
    objective TEXT,
    parent TEXT,
    labels TEXT NOT NULL,
    assignee TEXT,
    url TEXT,
    source_updated_at INTEGER,
    observed_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS ticket_observations_by_ticket
    ON ticket_observations(source, reference, seq);
CREATE INDEX IF NOT EXISTS ticket_observations_by_time ON ticket_observations(observed_at, seq);
CREATE TRIGGER IF NOT EXISTS ticket_observations_no_update BEFORE UPDATE ON ticket_observations
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS ticket_observations_no_delete BEFORE DELETE ON ticket_observations
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS session_work (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    source TEXT,
    reference TEXT,
    objective TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS session_work_by_session ON session_work(session_id, seq);
CREATE INDEX IF NOT EXISTS session_work_by_ticket ON session_work(source, reference);
CREATE INDEX IF NOT EXISTS session_work_by_objective ON session_work(objective);
CREATE TRIGGER IF NOT EXISTS session_work_no_update BEFORE UPDATE ON session_work
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS session_work_no_delete BEFORE DELETE ON session_work
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS turn_usage (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    model TEXT NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_written_tokens INTEGER NOT NULL,
    cost_micro_usd INTEGER,
    created_at INTEGER NOT NULL,
    step INTEGER NOT NULL DEFAULT 0,
    system_tokens INTEGER NOT NULL DEFAULT 0,
    instructions_tokens INTEGER NOT NULL DEFAULT 0,
    tools_tokens INTEGER NOT NULL DEFAULT 0,
    history_tokens INTEGER NOT NULL DEFAULT 0,
    tool_output_tokens INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS plugin_usage (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    turn INTEGER NOT NULL,
    plugin TEXT NOT NULL,
    tokens INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS plugin_usage_by_session ON plugin_usage(session_id, turn);
CREATE TRIGGER IF NOT EXISTS plugin_usage_no_update BEFORE UPDATE ON plugin_usage
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS plugin_usage_no_delete BEFORE DELETE ON plugin_usage
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE INDEX IF NOT EXISTS turn_usage_by_session ON turn_usage(session_id, seq);
CREATE TRIGGER IF NOT EXISTS turn_usage_no_update BEFORE UPDATE ON turn_usage
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS turn_usage_no_delete BEFORE DELETE ON turn_usage
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

/// The most rows one read returns, whatever the caller asks.
const MAX_PAGE: usize = 1000;

/// The sessions one cost read sums, at most.
const MAX_SESSIONS: usize = 500;

/// A ticket as a synchronisation saw it in its source.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TicketObservation {
    /// The source, by its kind and place: `backlog:<path>`, `github:<owner>/<repo>`.
    pub source: String,
    /// The ticket in its source: `#87`, or the fingerprint of a backlog line.
    pub reference: String,
    pub title: String,
    /// The state, as `tmrw-work` names it.
    pub state: String,
    pub objective: Option<String>,
    /// The reference of the epic it belongs to.
    pub parent: Option<String>,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub url: Option<String>,
    /// When the source says it changed, in milliseconds since the epoch.
    pub source_updated_at: Option<i64>,
}

/// An observation with its place in the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedTicket {
    pub seq: i64,
    /// When tmrw saw it, in milliseconds since the epoch.
    pub observed_at: i64,
    pub ticket: TicketObservation,
    /// The state the observation before it had, `None` for the first one: a transition reads
    /// from it to `ticket.state`.
    pub previous_state: Option<String>,
}

/// What a session works on: a ticket, an objective, or both.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionWork {
    pub session_id: String,
    pub source: Option<String>,
    pub reference: Option<String>,
    pub objective: Option<String>,
}

/// What the calls to the model of a set of sessions cost, and what the prompt cache did for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionsCost {
    pub turns: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// In millionths of a dollar, at list prices; the calls of a model without known prices
    /// count nothing.
    pub cost_micro_usd: u64,
    /// Tokens read from the prompt cache, and every token of input sent (read, written or
    /// neither), from `cache_turns`.
    pub cache_read_tokens: u64,
    pub cache_input_tokens: u64,
}

impl SessionsCost {
    /// The share of the input read from the cache, `None` before any call.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        (self.cache_input_tokens > 0)
            .then(|| self.cache_read_tokens as f64 / self.cache_input_tokens as f64)
    }
}

impl Journal {
    /// What each plugin put in the requests of `sessions`, summed over their calls, the heaviest
    /// first.
    pub fn plugin_tokens(&self, sessions: &[String]) -> Result<Vec<(String, u64)>, Error> {
        let sessions = &sessions[..sessions.len().min(MAX_SESSIONS)];
        if sessions.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; sessions.len()].join(",");
        let mut statement = self.conn.prepare(&format!(
            "SELECT plugin, SUM(tokens) AS total FROM plugin_usage
             WHERE session_id IN ({marks}) GROUP BY plugin ORDER BY total DESC"
        ))?;
        let rows = statement.query_map(params_from_iter(sessions), |row| {
            Ok((
                row.get(0)?,
                u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })?;
        rows.collect::<Result<_, _>>().map_err(Error::from)
    }

    /// What each plugin put in the requests of every session since `since` (ms), the heaviest
    /// first.
    pub fn plugin_tokens_since(&self, since: i64) -> Result<Vec<(String, u64)>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT plugin, SUM(tokens) AS total FROM plugin_usage
             WHERE created_at >= ?1 GROUP BY plugin ORDER BY total DESC",
        )?;
        let rows = statement.query_map(params![since], |row| {
            Ok((
                row.get(0)?,
                u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
            ))
        })?;
        rows.collect::<Result<_, _>>().map_err(Error::from)
    }

    /// Records a ticket as a synchronisation saw it, and returns its number. The caller writes
    /// only the changes: two equal observations in a row are two rows.
    pub fn record_ticket_observation(&self, ticket: &TicketObservation) -> Result<i64, Error> {
        self.conn
            .prepare_cached(
                "INSERT INTO ticket_observations (source, reference, title, state, objective,
                     parent, labels, assignee, url, source_updated_at, observed_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            )?
            .execute(params![
                ticket.source,
                ticket.reference,
                ticket.title,
                ticket.state,
                ticket.objective,
                ticket.parent,
                serde_json::to_string(&ticket.labels).expect("labels are strings"),
                ticket.assignee,
                ticket.url,
                ticket.source_updated_at,
                now_ms()
            ])?;
        Ok(self.conn.last_insert_rowid())
    }

    /// The last state seen of each ticket of `source`, by reference, the page after `after` (a
    /// reference, `None` for the first page), `limit` at most.
    pub fn latest_tickets(
        &self,
        source: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ObservedTicket>, Error> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM ticket_observations o
             WHERE o.seq IN (SELECT MAX(seq) FROM ticket_observations
                             WHERE source = ?1 AND reference > ?2 GROUP BY reference)
             ORDER BY o.reference LIMIT ?3"
        ))?;
        let rows =
            statement.query_map(params![source, after.unwrap_or(""), page(limit)], observed)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The observations since `since` (ms since the epoch), every source, oldest first, the page
    /// after the number `after` (0 for the first), `limit` at most: the transitions of the
    /// digest and of the pace.
    pub fn ticket_transitions(
        &self,
        since: i64,
        after: i64,
        limit: usize,
    ) -> Result<Vec<ObservedTicket>, Error> {
        let mut statement = self.conn.prepare_cached(&format!(
            "SELECT {COLUMNS} FROM ticket_observations o
             WHERE o.observed_at >= ?1 AND o.seq > ?2 ORDER BY o.seq LIMIT ?3"
        ))?;
        let rows = statement.query_map(params![since, after, page(limit)], observed)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Links a session to the ticket or the objective it works on.
    pub fn record_session_work(&self, work: &SessionWork) -> Result<(), Error> {
        self.conn
            .prepare_cached(
                "INSERT INTO session_work (session_id, source, reference, objective, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                work.session_id,
                work.source,
                work.reference,
                work.objective,
                now_ms()
            ])?;
        Ok(())
    }

    /// What `session_id` was last linked to, if anything.
    pub fn session_work(&self, session_id: &str) -> Result<Option<SessionWork>, Error> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .prepare_cached(
                "SELECT session_id, source, reference, objective FROM session_work
                 WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
            )?
            .query_row([session_id], session_work)
            .optional()?)
    }

    /// The model of the last call `session_id` made, if it made one.
    pub fn last_model(&self, session_id: &str) -> Result<Option<String>, Error> {
        use rusqlite::OptionalExtension;
        Ok(self
            .conn
            .prepare_cached(
                "SELECT model FROM turn_usage WHERE session_id = ?1 ORDER BY seq DESC LIMIT 1",
            )?
            .query_row([session_id], |row| row.get(0))
            .optional()?)
    }

    /// The sessions linked to the ticket `reference` of `source`, oldest link first.
    pub fn ticket_sessions(
        &self,
        source: &str,
        reference: &str,
        limit: usize,
    ) -> Result<Vec<String>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT session_id FROM session_work WHERE source = ?1 AND reference = ?2
             GROUP BY session_id ORDER BY MIN(seq) LIMIT ?3",
        )?;
        let rows =
            statement.query_map(params![source, reference, page(limit)], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The budget in dollars the last observation of the ticket sets with a `budget:<usd>`
    /// label; `None` when it sets none or the ticket was never seen.
    pub fn ticket_budget_usd(&self, source: &str, reference: &str) -> Result<Option<f64>, Error> {
        use rusqlite::OptionalExtension;
        let labels: Option<String> = self
            .conn
            .prepare_cached(
                "SELECT labels FROM ticket_observations WHERE source = ?1 AND reference = ?2
                 ORDER BY seq DESC LIMIT 1",
            )?
            .query_row(params![source, reference], |row| row.get(0))
            .optional()?;
        let labels: Vec<String> = labels
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        Ok(labels.iter().find_map(|label| {
            label
                .strip_prefix("budget:")
                .and_then(|usd| usd.trim().trim_start_matches('$').parse::<f64>().ok())
                .filter(|usd| usd.is_finite() && *usd > 0.0)
        }))
    }

    /// The sessions linked to the objective `objective`, oldest link first.
    pub fn objective_sessions(&self, objective: &str, limit: usize) -> Result<Vec<String>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT session_id FROM session_work WHERE objective = ?1
             GROUP BY session_id ORDER BY MIN(seq) LIMIT ?2",
        )?;
        let rows = statement.query_map(params![objective, page(limit)], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records the usage of one call to the model, with its list-price cost.
    pub fn record_turn_usage(
        &self,
        session_id: &str,
        model: &str,
        usage: &Usage,
    ) -> Result<(), Error> {
        insert_turn_usage(
            &self.conn,
            session_id,
            model,
            usage,
            &ContextParts::default(),
        )
    }

    /// The cost and the cache of every call to the model since `since_ms` (milliseconds since
    /// the epoch), whatever the session.
    pub fn cost_since(&self, since_ms: i64) -> Result<SessionsCost, Error> {
        let unsigned = |value: i64| u64::try_from(value).unwrap_or(0);
        let mut cost = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0),
                 COALESCE(SUM(cost_micro_usd), 0)
             FROM turn_usage WHERE created_at >= ?1",
            [since_ms],
            |row| {
                Ok(SessionsCost {
                    turns: unsigned(row.get(0)?),
                    input_tokens: unsigned(row.get(1)?),
                    output_tokens: unsigned(row.get(2)?),
                    cost_micro_usd: unsigned(row.get(3)?),
                    ..SessionsCost::default()
                })
            },
        )?;
        (cost.cache_read_tokens, cost.cache_input_tokens) = self.conn.query_row(
            "SELECT COALESCE(SUM(read_tokens), 0),
                 COALESCE(SUM(read_tokens + written_tokens + input_tokens), 0)
             FROM cache_turns WHERE created_at >= ?1",
            [since_ms],
            |row| Ok((unsigned(row.get(0)?), unsigned(row.get(1)?))),
        )?;
        Ok(cost)
    }

    /// The cost and the cache of `sessions`, the first 500 of them.
    pub fn sessions_cost(&self, sessions: &[String]) -> Result<SessionsCost, Error> {
        let sessions = &sessions[..sessions.len().min(MAX_SESSIONS)];
        if sessions.is_empty() {
            return Ok(SessionsCost::default());
        }
        let marks = vec!["?"; sessions.len()].join(",");
        let unsigned = |value: i64| u64::try_from(value).unwrap_or(0);
        let mut cost = self.conn.query_row(
            &format!(
                "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0),
                     COALESCE(SUM(cost_micro_usd), 0)
                 FROM turn_usage WHERE session_id IN ({marks})"
            ),
            params_from_iter(sessions),
            |row| {
                Ok(SessionsCost {
                    turns: unsigned(row.get(0)?),
                    input_tokens: unsigned(row.get(1)?),
                    output_tokens: unsigned(row.get(2)?),
                    cost_micro_usd: unsigned(row.get(3)?),
                    ..SessionsCost::default()
                })
            },
        )?;
        (cost.cache_read_tokens, cost.cache_input_tokens) = self.conn.query_row(
            &format!(
                "SELECT COALESCE(SUM(read_tokens), 0),
                     COALESCE(SUM(read_tokens + written_tokens + input_tokens), 0)
                 FROM cache_turns WHERE session_id IN ({marks})"
            ),
            params_from_iter(sessions),
            |row| Ok((unsigned(row.get(0)?), unsigned(row.get(1)?))),
        )?;
        Ok(cost)
    }
}

const COLUMNS: &str = "o.seq, o.observed_at, o.source, o.reference, o.title, o.state, o.objective,
    o.parent, o.labels, o.assignee, o.url, o.source_updated_at,
    (SELECT p.state FROM ticket_observations p
     WHERE p.source = o.source AND p.reference = o.reference AND p.seq < o.seq
     ORDER BY p.seq DESC LIMIT 1)";

fn page(limit: usize) -> i64 {
    i64::try_from(limit.min(MAX_PAGE)).unwrap_or(0)
}

fn observed(row: &Row<'_>) -> rusqlite::Result<ObservedTicket> {
    let labels: String = row.get(8)?;
    Ok(ObservedTicket {
        seq: row.get(0)?,
        observed_at: row.get(1)?,
        ticket: TicketObservation {
            source: row.get(2)?,
            reference: row.get(3)?,
            title: row.get(4)?,
            state: row.get(5)?,
            objective: row.get(6)?,
            parent: row.get(7)?,
            labels: serde_json::from_str(&labels).unwrap_or_default(),
            assignee: row.get(9)?,
            url: row.get(10)?,
            source_updated_at: row.get(11)?,
        },
        previous_state: row.get(12)?,
    })
}

fn session_work(row: &Row<'_>) -> rusqlite::Result<SessionWork> {
    Ok(SessionWork {
        session_id: row.get(0)?,
        source: row.get(1)?,
        reference: row.get(2)?,
        objective: row.get(3)?,
    })
}

pub(crate) fn insert_turn_usage(
    conn: &rusqlite::Connection,
    session_id: &str,
    model: &str,
    usage: &Usage,
    parts: &ContextParts,
) -> Result<(), Error> {
    let count = |tokens: u64| i64::try_from(tokens).unwrap_or(i64::MAX);
    let micro = usage
        .call_cost_usd(model)
        .map(|usd| (usd * 1_000_000.0).round() as i64);
    conn.prepare_cached(
        "INSERT INTO turn_usage (session_id, model, input_tokens, output_tokens,
                     cache_read_tokens, cache_written_tokens, cost_micro_usd, created_at, step,
                     system_tokens, instructions_tokens, tools_tokens, history_tokens,
                     tool_output_tokens, reasoning_tokens)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                     (SELECT COUNT(*) FROM step_outcomes WHERE session_id = ?1),
                     ?9, ?10, ?11, ?12, ?13, ?14)",
    )?
    .execute(params![
        session_id,
        model,
        count(usage.input_tokens),
        count(usage.output_tokens),
        count(usage.cache_read_input_tokens),
        count(usage.cache_creation_input_tokens),
        micro,
        now_ms(),
        count(parts.system),
        count(parts.instructions),
        count(parts.tools),
        count(parts.history),
        count(parts.tool_outputs),
        count(usage.reasoning_tokens),
    ])?;
    Ok(())
}

/// Keeps what each plugin put in the request of the call that just ended (the last `turn_usage`
/// row of the session is that call).
pub(crate) fn insert_plugin_usage(
    conn: &rusqlite::Connection,
    session_id: &str,
    plugins: &[tmrw_core::PluginTokens],
) -> Result<(), Error> {
    let mut insert = conn.prepare_cached(
        "INSERT INTO plugin_usage (session_id, turn, plugin, tokens, created_at)
         VALUES (?1, (SELECT COUNT(*) FROM turn_usage WHERE session_id = ?1), ?2, ?3, ?4)",
    )?;
    for entry in plugins {
        insert.execute(params![
            session_id,
            entry.plugin,
            i64::try_from(entry.tokens).unwrap_or(i64::MAX),
            now_ms()
        ])?;
    }
    Ok(())
}
