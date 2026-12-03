//! Retention and purge of the journal (ADR 0003, amended on 2026-12-03). The journal is
//! append-only everywhere but here: the thread that writes deletes whole sessions, their subagents
//! and outputs with them, in one transaction that lifts the triggers and puts them back. Before
//! that, what the sessions cost and how their steps ended is added to `retained_metrics`, by day,
//! project, model and account, which no purge touches. `retention_runs` notes each pass, so that the
//! one at startup runs once a day at most.

use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, now_ms};

/// Created with the rest of the schema, version 18.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS retained_metrics (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    day TEXT NOT NULL,
    project TEXT NOT NULL,
    model TEXT NOT NULL,
    account TEXT NOT NULL,
    sessions INTEGER NOT NULL,
    calls INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    cache_read_tokens INTEGER NOT NULL,
    cache_written_tokens INTEGER NOT NULL,
    cost_micro_usd INTEGER NOT NULL,
    outcomes TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS retained_metrics_by_day ON retained_metrics(day, project);
CREATE TRIGGER IF NOT EXISTS retained_metrics_no_update BEFORE UPDATE ON retained_metrics
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS retained_metrics_no_delete BEFORE DELETE ON retained_metrics
    BEGIN SELECT RAISE(ABORT, 'the metrics are kept for good'); END;
CREATE TABLE IF NOT EXISTS retention_runs (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    cutoff INTEGER,
    project TEXT,
    sessions INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TRIGGER IF NOT EXISTS retention_runs_no_update BEFORE UPDATE ON retention_runs
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS retention_runs_no_delete BEFORE DELETE ON retention_runs
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

/// The tables a purge never touches, whatever their columns.
const KEPT: [&str; 3] = ["retained_metrics", "retention_runs", "route_cells"];

/// The sessions one pass deletes at most, subagents apart: the thread that writes goes back to
/// the rows of the sessions between two passes.
const ROOTS_PER_PASS: usize = 100;

/// A day, in milliseconds.
const DAY_MS: i64 = 86_400_000;

/// What a pass deletes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prune {
    /// Only sessions whose last message is older than this instant (milliseconds since the epoch).
    pub before: Option<i64>,
    /// Only sessions of this directory or of one under it.
    pub project: Option<String>,
    /// List what would be deleted, delete nothing.
    pub dry_run: bool,
    /// Skip the pass when one ran less than a day ago (the pass at startup).
    pub daily: bool,
}

impl Prune {
    /// The sessions idle for more than `days` days.
    pub fn older_than(days: u32, now_ms: i64) -> Self {
        Self {
            before: Some(now_ms - i64::from(days) * DAY_MS),
            project: None,
            dry_run: false,
            daily: false,
        }
    }

    /// Every session of `project`, whatever its age.
    pub fn project(project: impl Into<String>) -> Self {
        Self {
            before: None,
            project: Some(project.into()),
            dry_run: false,
            daily: false,
        }
    }

    pub fn dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    pub fn daily(mut self) -> Self {
        self.daily = true;
        self
    }

    fn kind(&self) -> &'static str {
        match (self.project.is_some(), self.daily) {
            (true, _) => "purge",
            (false, true) => "daily",
            (false, false) => "prune",
        }
    }
}

/// A session a pass deleted, or would delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrunedSession {
    pub id: String,
    pub cwd: String,
    /// The subagent sessions under it, deleted with it.
    pub children: Vec<String>,
}

/// What a pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pruned {
    pub sessions: Vec<PrunedSession>,
    /// The rows deleted (or that would be), all tables together.
    pub rows: u64,
    /// The prompts typed in the project that a purge deletes beyond those of its sessions.
    pub prompts: u64,
    /// The pass stopped at its bound: another one has more to delete.
    pub more: bool,
    /// Skipped: a pass ran less than a day ago.
    pub skipped: bool,
}

impl Pruned {
    pub(crate) fn absorb(&mut self, other: Pruned) {
        self.sessions.extend(other.sessions);
        self.rows += other.rows;
        self.prompts += other.prompts;
        self.more = other.more;
        self.skipped = other.skipped;
    }
}

/// Runs one pass on `conn`, from the thread that writes.
pub(crate) fn prune(conn: &mut Connection, request: &Prune) -> Result<Pruned, Error> {
    let tx = conn.transaction()?;
    if request.daily && !request.dry_run {
        let last: Option<i64> = tx
            .query_row(
                "SELECT MAX(created_at) FROM retention_runs WHERE kind = 'daily'",
                [],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if last.is_some_and(|last| now_ms() - last < DAY_MS) {
            return Ok(Pruned {
                skipped: true,
                ..Pruned::default()
            });
        }
    }
    let bound = match request.dry_run {
        true => usize::MAX,
        false => ROOTS_PER_PASS,
    };
    let mut roots = candidates(&tx, request)?;
    let more = roots.len() > bound;
    roots.truncate(bound);
    tx.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS pruned_ids (id TEXT PRIMARY KEY);
         DELETE FROM temp.pruned_ids;",
    )?;
    let mut sessions = Vec::with_capacity(roots.len());
    for (id, cwd) in roots {
        let children = descendants(&tx, &id)?;
        for one in std::iter::once(&id).chain(&children) {
            tx.execute(
                "INSERT OR IGNORE INTO temp.pruned_ids (id) VALUES (?1)",
                [one],
            )?;
        }
        sessions.push(PrunedSession { id, cwd, children });
    }
    let tables = session_tables(&tx)?;
    let mut rows = 0_u64;
    for table in &tables {
        rows += count(
            &tx,
            &format!("SELECT COUNT(*) FROM {table} WHERE session_id IN (SELECT id FROM temp.pruned_ids)"),
        )?;
    }
    rows += count(
        &tx,
        "SELECT COUNT(*) FROM sessions WHERE id IN (SELECT id FROM temp.pruned_ids)",
    )?;
    let project_prompts = request.project.as_deref().map(|project| {
        (
            "FROM typed_prompts WHERE (cwd = ?1 OR substr(cwd, 1, length(?1) + 1) = ?1 || '/')
             AND session_id NOT IN (SELECT id FROM temp.pruned_ids)",
            project.trim_end_matches('/').to_owned(),
        )
    });
    let mut prompts = 0;
    if let Some((from, project)) = &project_prompts {
        prompts = tx.query_row(&format!("SELECT COUNT(*) {from}"), [project], |row| {
            row.get::<_, i64>(0)
        })? as u64;
    }
    let pruned = Pruned {
        sessions,
        rows,
        prompts,
        more,
        skipped: false,
    };
    if request.dry_run {
        tx.execute("DELETE FROM temp.pruned_ids", [])?;
        tx.commit()?;
        return Ok(pruned);
    }
    if !pruned.sessions.is_empty() {
        retain_metrics(&tx)?;
    }
    // The triggers that refuse a delete are lifted for this transaction only.
    let triggers: Vec<(String, String)> = {
        let mut statement = tx.prepare(
            "SELECT name, sql FROM sqlite_master WHERE type = 'trigger'
             AND name LIKE '%\\_no\\_delete' ESCAPE '\\'",
        )?;
        let found = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        found.collect::<Result<_, _>>()?
    };
    for (name, _) in &triggers {
        tx.execute_batch(&format!("DROP TRIGGER IF EXISTS \"{name}\";"))?;
    }
    for table in &tables {
        tx.execute(
            &format!("DELETE FROM {table} WHERE session_id IN (SELECT id FROM temp.pruned_ids)"),
            [],
        )?;
    }
    tx.execute(
        "DELETE FROM sessions WHERE id IN (SELECT id FROM temp.pruned_ids)",
        [],
    )?;
    if let Some((from, project)) = &project_prompts {
        tx.execute(&format!("DELETE {from}"), [project])?;
    }
    for (_, sql) in &triggers {
        tx.execute_batch(&format!("{sql};"))?;
    }
    tx.execute("DELETE FROM temp.pruned_ids", [])?;
    tx.execute(
        "INSERT INTO retention_runs (kind, cutoff, project, sessions, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            request.kind(),
            request.before,
            request.project,
            pruned.sessions.len() as i64,
            now_ms()
        ],
    )?;
    tx.commit()?;
    // Gives the freed pages back to the file, when the journal was created to allow it.
    conn.execute_batch("PRAGMA incremental_vacuum;")?;
    Ok(pruned)
}

/// The top sessions the request selects, oldest first. A session that a kept branch reads from
/// (`forked_from`) is kept with it.
fn candidates(conn: &Connection, request: &Prune) -> Result<Vec<(String, String)>, Error> {
    let project = request
        .project
        .as_deref()
        .map(|project| project.trim_end_matches('/').to_owned());
    let mut statement = conn.prepare(
        "SELECT s.id, s.cwd, MAX(s.created_at, COALESCE(
                 (SELECT MAX(m.created_at) FROM messages m WHERE m.session_id = s.id
                     OR m.session_id IN (SELECT c.id FROM sessions c WHERE c.parent_id = s.id)),
                 0)) AS last
         FROM sessions s
         WHERE s.parent_id IS NULL
           AND (?1 IS NULL OR s.cwd = ?1 OR substr(s.cwd, 1, length(?1) + 1) = ?1 || '/')
         ORDER BY last",
    )?;
    let found = statement.query_map([&project], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?))
    })?;
    let mut selected = Vec::new();
    for row in found {
        let (id, cwd, last) = row?;
        if request.before.is_none_or(|before| last < before) {
            selected.push((id, cwd));
        }
    }
    // Keep what a kept branch reads, until nothing changes.
    let mut branches = conn.prepare_cached("SELECT id FROM sessions WHERE forked_from = ?1")?;
    loop {
        let ids: std::collections::HashSet<&str> =
            selected.iter().map(|(id, _)| id.as_str()).collect();
        let mut kept = None;
        for (index, (id, _)) in selected.iter().enumerate() {
            let read: Vec<String> = branches
                .query_map([id], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            if read.iter().any(|branch| !ids.contains(branch.as_str())) {
                kept = Some(index);
                break;
            }
        }
        match kept {
            Some(index) => {
                selected.remove(index);
            }
            None => break,
        }
    }
    Ok(selected)
}

/// The subagent sessions under `id`, at any depth.
fn descendants(conn: &Connection, id: &str) -> Result<Vec<String>, Error> {
    let mut statement = conn.prepare_cached("SELECT id FROM sessions WHERE parent_id = ?1")?;
    let mut found = Vec::new();
    let mut next = vec![id.to_owned()];
    while let Some(parent) = next.pop() {
        let children: Vec<String> = statement
            .query_map([&parent], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        next.extend(children.iter().cloned());
        found.extend(children);
    }
    Ok(found)
}

/// The tables with a `session_id`, those kept for good apart.
fn session_tables(conn: &Connection) -> Result<Vec<String>, Error> {
    let mut statement = conn.prepare(
        "SELECT m.name FROM sqlite_master m WHERE m.type = 'table'
         AND EXISTS (SELECT 1 FROM pragma_table_info(m.name) WHERE name = 'session_id')
         ORDER BY m.name",
    )?;
    let names = statement.query_map([], |row| row.get::<_, String>(0))?;
    Ok(names
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|name| !KEPT.contains(&name.as_str()))
        .collect())
}

fn count(conn: &Connection, sql: &str) -> Result<u64, Error> {
    Ok(conn.query_row(sql, [], |row| row.get::<_, i64>(0))?.max(0) as u64)
}

/// A cell of the metrics: day, project, model, account.
type Cell = (String, String, String, String);

#[derive(Default)]
struct Totals {
    sessions: i64,
    calls: i64,
    input: i64,
    output: i64,
    cache_read: i64,
    cache_written: i64,
    cost: i64,
    outcomes: BTreeMap<String, i64>,
}

/// Adds what the sessions about to go cost, and how their steps ended, to `retained_metrics`.
/// A subagent counts in the project and the account of the session above it.
fn retain_metrics(conn: &Connection) -> Result<(), Error> {
    const OWNER: &str = "
        WITH RECURSIVE owner(id, cwd, account) AS (
            SELECT s.id, s.cwd, s.account FROM sessions s
            WHERE s.id IN (SELECT id FROM temp.pruned_ids) AND s.parent_id IS NULL
            UNION
            SELECT c.id, o.cwd, COALESCE(c.account, o.account) FROM sessions c
            JOIN owner o ON c.parent_id = o.id
        )";
    let mut cells: BTreeMap<Cell, Totals> = BTreeMap::new();
    let mut usage = conn.prepare(&format!(
        "{OWNER}
         SELECT strftime('%Y-%m-%d', u.created_at / 1000, 'unixepoch'), o.cwd, u.model,
                COALESCE(o.account, ''), COUNT(DISTINCT u.session_id), COUNT(*),
                SUM(u.input_tokens), SUM(u.output_tokens), SUM(u.cache_read_tokens),
                SUM(u.cache_written_tokens), COALESCE(SUM(u.cost_micro_usd), 0)
         FROM turn_usage u JOIN owner o ON o.id = u.session_id
         GROUP BY 1, 2, 3, 4"
    ))?;
    let rows = usage.query_map([], |row| {
        Ok((
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?),
            [
                row.get::<_, i64>(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
                row.get(10)?,
            ],
        ))
    })?;
    for row in rows {
        let (cell, [sessions, calls, input, output, cache_read, cache_written, cost]) = row?;
        let totals = cells.entry(cell).or_default();
        totals.sessions += sessions;
        totals.calls += calls;
        totals.input += input;
        totals.output += output;
        totals.cache_read += cache_read;
        totals.cache_written += cache_written;
        totals.cost += cost;
    }
    let mut outcomes = conn.prepare(&format!(
        "{OWNER}
         SELECT strftime('%Y-%m-%d', s.created_at / 1000, 'unixepoch'), o.cwd, s.model,
                COALESCE(o.account, ''), s.outcome, COUNT(*)
         FROM step_outcomes s JOIN owner o ON o.id = s.session_id
         GROUP BY 1, 2, 3, 4, 5"
    ))?;
    let rows = outcomes.query_map([], |row| {
        Ok((
            (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?),
            row.get::<_, String>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;
    for row in rows {
        let (cell, outcome, n) = row?;
        *cells.entry(cell).or_default().outcomes.entry(outcome).or_default() += n;
    }
    let mut insert = conn.prepare(
        "INSERT INTO retained_metrics (day, project, model, account, sessions, calls,
             input_tokens, output_tokens, cache_read_tokens, cache_written_tokens, cost_micro_usd,
             outcomes, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )?;
    let at = now_ms();
    for ((day, project, model, account), totals) in cells {
        insert.execute(params![
            day,
            project,
            model,
            account,
            totals.sessions,
            totals.calls,
            totals.input,
            totals.output,
            totals.cache_read,
            totals.cache_written,
            totals.cost,
            serde_json::to_string(&totals.outcomes).unwrap_or_else(|_| "{}".to_owned()),
            at
        ])?;
    }
    Ok(())
}
