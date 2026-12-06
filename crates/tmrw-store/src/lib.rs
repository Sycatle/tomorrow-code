//! Append-only SQLite journal, projections, work items and metrics (ADR 0003, 0009).
//!
//! The sessions and their messages, enough to resume one. Reads go through [`Journal`]; the
//! sessions write through one [`Writer`] thread that commits by group. Secrets are masked by
//! the core before they reach the journal; `tmrw db prune` erases what is past retention.

mod artifact;
mod graph;
mod inbox;
mod insights;
mod mission;
mod package;
mod route;
mod routine;
mod share;
mod stagnation;
mod transfer;
mod work;
mod workflow;
mod writer;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, ErrorCode, OptionalExtension, TransactionBehavior, params};
use tmrw_provider::{AccountSwitch, CacheTurn, MissCause, Role, SharedMessage};

pub use artifact::ArtifactVersion;
pub use graph::{NewNode, NodeId, NodeKind, NodeState, TaskGraph, TaskNode, TaskRun};
pub use insights::{SessionInsight, render_html as insights_html};
pub use mission::{Criterion, LedgerEntry, LedgerKind, MissionLedger, MissionReport};
pub use package::{PACKAGE_VERSION, SessionPackage};
pub use routine::{RoutineLog, Stored, Subject};
pub use share::SHARE_TTL_MS;
pub use tmrw_core::INTERRUPTED;
use tmrw_core::{
    ContextEdit, Decision, JournaledEdit, JournaledMessage, SecurityEvent, SubagentEnd,
};
pub use transfer::{EXPORT_VERSION, SessionFile};
pub use work::{ObservedTicket, SessionWork, SessionsCost, TicketObservation};
pub use writer::Writer;

/// Messages read per query when a session is loaded: memory stays bounded by the page.
const PAGE: i64 = 512;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("journal I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("journal database: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// A consistent copy of the journal `from` (WAL included) at `to`; nothing to copy when the
/// journal does not exist yet.
///
/// # Errors
/// The journal cannot be read or the copy cannot be written.
pub fn copy_journal(from: &Path, to: &Path) -> Result<(), Error> {
    if !from.exists() {
        return Ok(());
    }
    let conn = Connection::open_with_flags(
        from,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.execute("VACUUM INTO ?1", [to.to_string_lossy().as_ref()])?;
    Ok(())
}

/// Rows are only ever inserted: triggers abort any `UPDATE` or `DELETE`. The schema version is
/// `user_version`; a migration adds tables or columns and never rewrites rows. Version 2 adds
/// `sessions.parent_id`, the session that launched a subagent. Version 3 adds `sessions.account`,
/// the account the session started on, and `account_switches`, the moves to another account of
/// the same provider when a subscription window ran out. Version 4 adds `context_edits`, the
/// masking and compaction events: `after_messages` is the number of messages of the session
/// committed before the edit, which tells a resume where to apply it. Version 5 adds
/// `tool_outputs`, the full text of the tool results that the model was shown cut (ADR 0018):
/// `seq` is the number in the `output:<seq>` reference the cut result carries. Version 6 adds
/// `cache_turns`, what the prompt cache did on each call to the model (ADR 0018). Version 7 adds
/// `context_decisions`, what the cost model decided about the context and the calculation that led
/// to it: `seq` is the number in the `own_edit(<seq>)` cause of the cache miss the rewrite made.
/// Version 8 adds `prompt_versions`, the version of the system prompt a session was opened with,
/// once per opening (a start, a resume, a change of model). Version 9 adds `security_events`, the
/// security decisions of a session (the judge's opinions first), each a JSON object named by its
/// `kind`. Version 10 adds `subagent_ends`, how the run of a subagent ended, filed under its
/// `status`: a subagent session without one never ended in the process that ran it. Version 11
/// adds `permission_modes`, the permission mode of a session at each opening and each change,
/// which a resume takes back: `after_messages` counts as in `context_edits`. Version 12 adds
/// `session_titles`, the names a session was given: `custom` by the person (`--name`, `/rename`),
/// `ai` by the small model after the first prompt; the last of each kind wins. Version 13 adds
/// `sessions.forked_from` and `sessions.fork_seq`: a branch (`/branch`, `--fork-session`) reads the
/// messages of the session it came from up to `fork_seq`, then its own, without copying anything.
/// From then on `after_messages` counts the messages of the whole chain. Version 14 adds
/// `typed_prompts`, the prompts the person typed, by directory: what ↑ and Ctrl+R go back to.
/// Version 15 adds the journal of the work (`work.rs`): `ticket_observations`, the tickets as each
/// synchronisation saw them in their source; `session_work`, the ticket or objective of a session;
/// `turn_usage`, the tokens and the list-price cost of each call to the model. Version 16 adds
/// `decisions` (`inbox.rs`), the inbox of the decisions that wait for a person: each change of a
/// decision is a new row, the last of which is where it stands. Version 17 adds the journal of
/// the Router (`route.rs`): `step_outcomes`, how each step ended, `route_decisions`, the decisions
/// of the Router with their calculation, and `route_cells`, the count of each cell, kept for good.
/// Version 18 adds `stagnations` (`stagnation.rs`), the thresholds of stagnation a session reached.
/// Version 19 adds the durable graph of tasks (`graph.rs`): `task_node_events`, `task_edges`, `task_runs`.
/// Version 21 adds to `turn_usage` the step of each call (the steps that ended before it) and how
/// its request divided: system, instructions, tools, history and tool outputs, in tokens.
/// An event row is stored whole up to `MAX_EVENT_BYTES`; a larger one is replaced by a stub that
/// keeps its head (`capped`).
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    cwd TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messages (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS messages_by_session ON messages(session_id, seq);
CREATE TABLE IF NOT EXISTS account_switches (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    provider TEXT NOT NULL,
    from_account TEXT NOT NULL,
    to_account TEXT NOT NULL,
    reason TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS account_switches_by_session ON account_switches(session_id, seq);
CREATE TABLE IF NOT EXISTS context_edits (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    after_messages INTEGER NOT NULL,
    edit TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS context_edits_by_session ON context_edits(session_id, seq);
CREATE TABLE IF NOT EXISTS tool_outputs (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    content TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS tool_outputs_by_session ON tool_outputs(session_id, seq);
CREATE TRIGGER IF NOT EXISTS tool_outputs_no_update BEFORE UPDATE ON tool_outputs
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS tool_outputs_no_delete BEFORE DELETE ON tool_outputs
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS cache_turns (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    read_tokens INTEGER NOT NULL,
    written_tokens INTEGER NOT NULL,
    written_1h_tokens INTEGER NOT NULL,
    input_tokens INTEGER NOT NULL,
    miss TEXT,
    idle_secs INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS cache_turns_by_session ON cache_turns(session_id, seq);
CREATE TRIGGER IF NOT EXISTS cache_turns_no_update BEFORE UPDATE ON cache_turns
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS cache_turns_no_delete BEFORE DELETE ON cache_turns
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS prompt_versions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    version TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS prompt_versions_by_session ON prompt_versions(session_id, seq);
CREATE TRIGGER IF NOT EXISTS prompt_versions_no_update BEFORE UPDATE ON prompt_versions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS prompt_versions_no_delete BEFORE DELETE ON prompt_versions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS context_decisions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    decision TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS context_decisions_by_session ON context_decisions(session_id, seq);
CREATE TRIGGER IF NOT EXISTS context_decisions_no_update BEFORE UPDATE ON context_decisions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS context_decisions_no_delete BEFORE DELETE ON context_decisions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS security_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    kind TEXT NOT NULL,
    event TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS security_events_by_session ON security_events(session_id, seq);
CREATE TRIGGER IF NOT EXISTS security_events_no_update BEFORE UPDATE ON security_events
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS security_events_no_delete BEFORE DELETE ON security_events
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS subagent_ends (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    status TEXT NOT NULL,
    end_state TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS subagent_ends_by_session ON subagent_ends(session_id, seq);
CREATE TRIGGER IF NOT EXISTS subagent_ends_no_update BEFORE UPDATE ON subagent_ends
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS subagent_ends_no_delete BEFORE DELETE ON subagent_ends
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS permission_modes (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    after_messages INTEGER NOT NULL,
    mode TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS permission_modes_by_session ON permission_modes(session_id, seq);
CREATE TRIGGER IF NOT EXISTS permission_modes_no_update BEFORE UPDATE ON permission_modes
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS permission_modes_no_delete BEFORE DELETE ON permission_modes
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS session_titles (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS session_titles_by_session ON session_titles(session_id, seq);
CREATE TRIGGER IF NOT EXISTS session_titles_no_update BEFORE UPDATE ON session_titles
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS session_titles_no_delete BEFORE DELETE ON session_titles
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS session_prs (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id),
    url TEXT NOT NULL,
    number INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS session_prs_by_number ON session_prs(number, seq);
CREATE TRIGGER IF NOT EXISTS session_prs_no_update BEFORE UPDATE ON session_prs
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS session_prs_no_delete BEFORE DELETE ON session_prs
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TABLE IF NOT EXISTS typed_prompts (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    cwd TEXT NOT NULL,
    session_id TEXT NOT NULL,
    text TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS typed_prompts_by_cwd ON typed_prompts(cwd, seq);
CREATE TRIGGER IF NOT EXISTS typed_prompts_no_update BEFORE UPDATE ON typed_prompts
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS typed_prompts_no_delete BEFORE DELETE ON typed_prompts
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS context_edits_no_update BEFORE UPDATE ON context_edits
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS context_edits_no_delete BEFORE DELETE ON context_edits
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS account_switches_no_update BEFORE UPDATE ON account_switches
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS account_switches_no_delete BEFORE DELETE ON account_switches
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS sessions_no_update BEFORE UPDATE ON sessions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS sessions_no_delete BEFORE DELETE ON sessions
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS messages_no_update BEFORE UPDATE ON messages
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
CREATE TRIGGER IF NOT EXISTS messages_no_delete BEFORE DELETE ON messages
    BEGIN SELECT RAISE(ABORT, 'the journal is append-only'); END;
";

pub struct Journal {
    conn: Connection,
}

impl Journal {
    /// Opens the journal at `path`, creating the file (0600) and its directory (0700).
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        Ok(Self {
            conn: connect(path.as_ref())?,
        })
    }

    /// Erases a session and every row that names it, its subagent sessions included. `false`
    /// when the journal holds no such session.
    pub fn delete_session(&self, id: &str) -> Result<bool, Error> {
        if !self.has_session(id)? {
            return Ok(false);
        }
        let tx = self.conn.unchecked_transaction()?;
        self.erase(&tx, id)?;
        tx.commit()?;
        Ok(true)
    }

    /// Erases every root session whose last message is older than `before_ms`, with what names
    /// it, and returns how many. A session without a message counts from its creation.
    pub fn prune_sessions(&self, before_ms: i64) -> Result<usize, Error> {
        let doomed = self.session_ids_older_than(before_ms)?;
        let tx = self.conn.unchecked_transaction()?;
        for id in &doomed {
            self.erase(&tx, id)?;
        }
        tx.commit()?;
        Ok(doomed.len())
    }

    /// How many root sessions `prune_sessions` would erase.
    pub fn sessions_older_than(&self, before_ms: i64) -> Result<usize, Error> {
        Ok(self.session_ids_older_than(before_ms)?.len())
    }

    fn session_ids_older_than(&self, before_ms: i64) -> Result<Vec<String>, Error> {
        Ok(self
            .conn
            .prepare(
                "SELECT s.id FROM sessions s WHERE s.parent_id IS NULL
                 AND COALESCE((SELECT MAX(m.created_at) FROM messages m WHERE m.session_id = s.id),
                              s.created_at) < ?1",
            )?
            .query_map([before_ms], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?)
    }

    /// Writes a consistent copy of the journal to `target`, which must not exist yet: the
    /// writers go on meanwhile (`VACUUM INTO`).
    pub fn backup(&self, target: &Path) -> Result<(), Error> {
        self.conn
            .execute("VACUUM INTO ?1", [target.to_string_lossy()])?;
        Ok(())
    }

    /// Gives the freed pages back to the file.
    pub fn vacuum(&self) -> Result<(), Error> {
        self.conn.execute_batch("VACUUM")?;
        Ok(())
    }

    /// The rows of `id` and of its subagent sessions, deleted inside `tx`. The append-only
    /// triggers are lifted for the deletion and put back before the transaction ends.
    fn erase(&self, tx: &rusqlite::Transaction<'_>, id: &str) -> Result<(), Error> {
        let mut doomed = vec![id.to_owned()];
        let mut next = 0;
        while let Some(parent) = doomed.get(next).cloned() {
            doomed.extend(self.children(&parent)?);
            next += 1;
        }
        let tables = self
            .conn
            .prepare(
                "SELECT m.name FROM sqlite_master m, pragma_table_info(m.name) c
                 WHERE m.type = 'table' AND c.name = 'session_id'",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let triggers = self
            .conn
            .prepare("SELECT name, sql FROM sqlite_master WHERE type = 'trigger' AND name LIKE '%\\_no\\_delete' ESCAPE '\\'")?
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        for (name, _) in &triggers {
            tx.execute(&format!("DROP TRIGGER \"{name}\""), [])?;
        }
        for session in &doomed {
            for table in &tables {
                tx.execute(
                    &format!("DELETE FROM \"{table}\" WHERE session_id = ?1"),
                    [session],
                )?;
            }
            tx.execute("DELETE FROM sessions WHERE id = ?1", [session])?;
        }
        for (_, sql) in &triggers {
            tx.execute(sql, [])?;
        }
        Ok(())
    }

    /// Hides the session from the listings (`archive`) or shows it again; `false` when the
    /// journal holds no such session.
    pub fn archive_session(&self, id: &str, archive: bool) -> Result<bool, Error> {
        let at = archive.then(now_ms);
        Ok(self.conn.execute(
            "UPDATE sessions SET archived_at = ?2 WHERE id = ?1",
            params![id, at],
        )? > 0)
    }

    /// The id a user typed: a session id, or the name given by `/rename` (the latest session
    /// of that name).
    pub fn resolve_session(&self, term: &str) -> Result<Option<String>, Error> {
        if self.has_session(term)? {
            return Ok(Some(term.to_owned()));
        }
        Ok(self
            .conn
            .query_row(
                "SELECT t.session_id FROM session_titles t
                 WHERE t.kind = 'custom' AND t.title = ?1 ORDER BY t.seq DESC LIMIT 1",
                [term],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Records a session once; opening a known id again changes nothing.
    pub fn open_session(&self, id: &str, cwd: &str) -> Result<(), Error> {
        self.open_session_as(id, cwd, None)
    }

    /// Like [`Journal::open_session`], with the name of the account the session starts on.
    pub fn open_session_as(&self, id: &str, cwd: &str, account: Option<&str>) -> Result<(), Error> {
        self.conn.execute(
            "INSERT OR IGNORE INTO sessions (id, cwd, created_at, account) VALUES (?1, ?2, ?3, ?4)",
            params![id, cwd, now_ms(), account],
        )?;
        Ok(())
    }

    /// The account the session started on, when it recorded one.
    pub fn session_account(&self, id: &str) -> Result<Option<String>, Error> {
        Ok(self
            .conn
            .query_row("SELECT account FROM sessions WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .flatten())
    }

    /// Records a move to another account, with the reason. The new account has no prompt cache
    /// of this conversation: its next call reads the whole prefix again.
    pub fn record_account_switch(
        &self,
        session_id: &str,
        switch: &AccountSwitch,
    ) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO account_switches (session_id, provider, from_account, to_account, reason, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                switch.provider,
                switch.from,
                switch.to,
                switch.reason,
                now_ms()
            ],
        )?;
        Ok(())
    }

    /// The account switches of a session, oldest first.
    pub fn account_switches(&self, session_id: &str) -> Result<Vec<AccountSwitch>, Error> {
        let mut statement = self.conn.prepare(
            "SELECT provider, from_account, to_account, reason FROM account_switches
             WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map([session_id], |row| {
            Ok(AccountSwitch {
                provider: row.get(0)?,
                from: row.get(1)?,
                to: row.get(2)?,
                reason: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records the session of a subagent under the session that launched it.
    pub fn open_child_session(&self, id: &str, parent_id: &str, cwd: &str) -> Result<(), Error> {
        self.conn.execute(
            "INSERT OR IGNORE INTO sessions (id, cwd, created_at, parent_id) VALUES (?1, ?2, ?3, ?4)",
            params![id, cwd, now_ms(), parent_id],
        )?;
        Ok(())
    }

    /// Records how the run of the subagent `session_id` ended.
    pub fn record_subagent_end(&self, session_id: &str, end: &SubagentEnd) -> Result<(), Error> {
        insert_subagent_end(&self.conn, session_id, end)
    }

    /// How the run of the subagent `session_id` ended; `None` when it never did in the process
    /// that ran it (killed with it), or when it is not a subagent, or ended in a way this version
    /// does not read.
    pub fn subagent_end(&self, session_id: &str) -> Result<Option<SubagentEnd>, Error> {
        let end = self
            .conn
            .query_row(
                "SELECT end_state FROM subagent_ends WHERE session_id = ?1
                 ORDER BY seq DESC LIMIT 1",
                [session_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(end.and_then(|json| serde_json::from_str(&json).ok()))
    }

    /// The subagent sessions launched by `parent_id`, oldest first.
    pub fn children(&self, parent_id: &str) -> Result<Vec<String>, Error> {
        let mut statement = self
            .conn
            .prepare("SELECT id FROM sessions WHERE parent_id = ?1 ORDER BY created_at, rowid")?;
        let rows = statement.query_map([parent_id], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn has_session(&self, id: &str) -> Result<bool, Error> {
        Ok(self
            .conn
            .query_row("SELECT 1 FROM sessions WHERE id = ?1", [id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    /// Writes the bytes of `message` as they are.
    pub fn append(&self, session_id: &str, message: &SharedMessage) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO messages (session_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                session_id,
                role_name(message.role()),
                message.content_json(),
                now_ms()
            ],
        )?;
        for url in pull_request_urls(message.content_json()) {
            self.record_pull_request(session_id, &url)?;
        }
        Ok(())
    }

    /// Links the session to the pull request at `url`, once.
    fn record_pull_request(&self, session_id: &str, url: &str) -> Result<(), Error> {
        let Some(number) = pull_request_number(url) else {
            return Ok(());
        };
        let known = self.conn.query_row(
            "SELECT 1 FROM session_prs WHERE session_id = ?1 AND url = ?2",
            params![session_id, url],
            |_| Ok(()),
        );
        if known.optional()?.is_none() {
            self.conn.execute(
                "INSERT INTO session_prs (session_id, url, number, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![session_id, url, number, now_ms()],
            )?;
        }
        Ok(())
    }

    /// The most recent session linked to the pull request `term`, a number or a URL:
    /// `--from-pr`.
    pub fn session_for_pr(&self, term: &str) -> Result<Option<String>, Error> {
        let term = term.trim().trim_start_matches('#');
        let (column, value): (&str, rusqlite::types::Value) = match term.parse::<i64>() {
            Ok(number) => ("number", number.into()),
            Err(_) => ("url", term.trim_end_matches('/').to_owned().into()),
        };
        Ok(self
            .conn
            .query_row(
                &format!(
                    "SELECT session_id FROM session_prs WHERE {column} = ?1
                     ORDER BY seq DESC LIMIT 1"
                ),
                params![value],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The messages of a session in the order they were appended, as the journal holds them: a
    /// session killed mid-call has a `tool_use` without its `tool_result`. The session repairs
    /// them when it reads them back, with the edits of [`Journal::context_edits`]
    /// (`ResumedHistory::replay` in `tmrw-core`).
    ///
    /// The rows are not parsed here: the session reads each one when it opens, and refuses to
    /// start on one it cannot read. A message keeps the text it was stored with, which the
    /// session then sends as it is. A row written before #58 may list the keys of its blocks in
    /// another order than the canonical one, or space them; it is sent unchanged, so the bytes
    /// of a resumed history differ from the ones sent before the upgrade. The first request
    /// after the upgrade is therefore one prompt-cache miss, and the next ones hit again.
    pub fn messages(&self, session_id: &str) -> Result<Vec<JournaledMessage>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT seq, role, content FROM messages WHERE session_id = ?1 AND seq > ?2
             AND seq <= ?4 ORDER BY seq LIMIT ?3",
        )?;
        let mut messages = Vec::new();
        // A branch reads the session it came from up to the point it left it, then its own.
        for (segment, bound) in lineage(&self.conn, session_id)? {
            let mut after = 0_i64;
            loop {
                let mut rows = statement.query(params![segment, after, PAGE, bound])?;
                let mut read = 0;
                while let Some(row) = rows.next()? {
                    read += 1;
                    after = row.get(0)?;
                    let role = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
                    let content = row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?;
                    messages.push(JournaledMessage {
                        role: match role {
                            "assistant" => Role::Assistant,
                            "system" => Role::System,
                            _ => Role::User,
                        },
                        json: content.to_owned(),
                    });
                }
                if read < PAGE {
                    break;
                }
            }
        }
        Ok(messages)
    }

    /// One page of the rows of `session_id` itself (a branch's earlier rows stay with the session
    /// it came from): at most `limit` messages after sequence `after`, with their sequence, so
    /// the TUI can re-read a folded turn without holding the whole history.
    pub fn messages_page(
        &self,
        session_id: &str,
        after: i64,
        limit: usize,
    ) -> Result<Vec<(i64, JournaledMessage)>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT seq, role, content FROM messages WHERE session_id = ?1 AND seq > ?2
             ORDER BY seq LIMIT ?3",
        )?;
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut rows = statement.query(params![session_id, after, limit])?;
        let mut page = Vec::new();
        while let Some(row) = rows.next()? {
            let role = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            let content = row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?;
            page.push((
                row.get(0)?,
                JournaledMessage {
                    role: match role {
                        "assistant" => Role::Assistant,
                        "system" => Role::System,
                        _ => Role::User,
                    },
                    json: content.to_owned(),
                },
            ));
        }
        Ok(page)
    }

    /// When each prompt of the person was sent, in milliseconds since the epoch, oldest first: the
    /// user messages with a text that is no reminder and no tool result, through the sessions a
    /// branch came from. `/rewind` puts the files back as they were at that time.
    pub fn prompt_times(&self, session_id: &str) -> Result<Vec<i64>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT m.created_at FROM messages m
             WHERE m.session_id = ?1 AND m.seq <= ?2 AND m.role = 'user' AND json_valid(m.content)
               AND EXISTS (SELECT 1 FROM json_each(m.content) b
                           WHERE json_extract(b.value, '$.type') = 'text'
                             AND json_extract(b.value, '$.text') NOT LIKE '<system-reminder>%')
               AND NOT EXISTS (SELECT 1 FROM json_each(m.content) b
                               WHERE json_extract(b.value, '$.type') = 'tool_result')
             ORDER BY m.seq",
        )?;
        let mut times = Vec::new();
        for (segment, bound) in lineage(&self.conn, session_id)? {
            let rows = statement.query_map(params![segment, bound], |row| row.get(0))?;
            for row in rows {
                times.push(row?);
            }
        }
        Ok(times)
    }

    /// Opens `id` as a branch of `from` at its last message: it reads the conversation of `from`
    /// so far, then its own (`/branch`, `--fork-session`). `from` stays as it is, resumable.
    ///
    /// With `turns`, the branch leaves `from` after that many prompts of the person instead
    /// (`/branch --turns N`); a number past the end keeps the whole conversation.
    pub fn open_fork(
        &self,
        id: &str,
        from: &str,
        cwd: &str,
        account: Option<&str>,
        turns: Option<usize>,
    ) -> Result<(), Error> {
        self.conn.execute(
            "INSERT OR IGNORE INTO sessions (id, cwd, created_at, account, forked_from, fork_seq)
             VALUES (?1, ?2, ?3, ?4, ?5, COALESCE(
                 (SELECT MIN(seq) - 1 FROM (
                      SELECT seq FROM messages WHERE session_id = ?5 AND role = 'user'
                      AND content NOT LIKE '%\"type\":\"tool_result\"%'
                      ORDER BY seq LIMIT -1 OFFSET ?6)),
                 (SELECT COALESCE(MAX(seq), 0) FROM messages WHERE session_id = ?5)))",
            params![
                id,
                cwd,
                now_ms(),
                account,
                from,
                turns.map_or(i64::MAX, |n| n as i64)
            ],
        )?;
        Ok(())
    }

    /// The session `id` is a branch of, when it is one.
    pub fn forked_from(&self, id: &str) -> Result<Option<String>, Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT forked_from FROM sessions WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Every skill invoked in the journal, the oldest first. Those since `tokens_since` (ms
    /// since the epoch) carry the tokens of the rest of their turn: the messages after the
    /// invocation until the next prompt of the person.
    pub fn skill_invocations(&self, tokens_since: i64) -> Result<Vec<SkillInvocation>, Error> {
        let mut statement = self.conn.prepare(
            "SELECT m.seq, m.session_id, s.cwd, m.role, m.content, m.created_at
             FROM messages m JOIN sessions s ON s.id = m.session_id
             WHERE (m.role = 'assistant' AND m.content LIKE '%\"name\":\"Skill\"%')
                OR (m.role = 'user' AND m.content LIKE '%<command-name>/%')
             ORDER BY m.seq",
        )?;
        let mut rows = statement.query([])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let role: String = row.get(3)?;
            let content: String = row.get(4)?;
            for skill in invoked_skills(&role, &content) {
                found.push((
                    seq,
                    SkillInvocation {
                        session_id: row.get(1)?,
                        cwd: row.get(2)?,
                        skill,
                        at_ms: row.get(5)?,
                        tokens: 0,
                    },
                ));
            }
        }
        let mut turn = self.conn.prepare(
            "SELECT COALESCE(SUM(LENGTH(content)), 0) FROM messages
             WHERE session_id = ?1 AND seq > ?2 AND seq < COALESCE((
                 SELECT MIN(seq) FROM messages
                 WHERE session_id = ?1 AND seq > ?2 AND role = 'user'
                   AND content NOT LIKE '%tool_result%'
                   AND content NOT LIKE '%Base directory for this skill%'
             ), 9223372036854775807)",
        )?;
        found
            .into_iter()
            .map(|(seq, mut invocation)| {
                if invocation.at_ms >= tokens_since {
                    let chars: i64 =
                        turn.query_row(params![invocation.session_id, seq], |row| row.get(0))?;
                    invocation.tokens = u64::try_from(chars).unwrap_or(0).div_ceil(4);
                }
                Ok(invocation)
            })
            .collect()
    }

    /// The Bash and MCP tool calls the assistant made in the sessions of the directory `cwd`:
    /// the tool and its input.
    pub fn shell_and_mcp_calls(
        &self,
        cwd: &str,
    ) -> Result<Vec<(String, serde_json::Value)>, Error> {
        let mut statement = self.conn.prepare(
            "SELECT m.content FROM messages m JOIN sessions s ON s.id = m.session_id
             WHERE s.cwd = ?1 AND m.role = 'assistant' AND m.content LIKE '%\"type\":\"tool_use\"%'",
        )?;
        let mut rows = statement.query([cwd])?;
        let mut calls = Vec::new();
        while let Some(row) = rows.next()? {
            let content: String = row.get(0)?;
            let Ok(serde_json::Value::Array(blocks)) = serde_json::from_str(&content) else {
                continue;
            };
            for block in blocks {
                let name = block.get("name").and_then(|name| name.as_str());
                if block.get("type").and_then(|kind| kind.as_str()) == Some("tool_use")
                    && let Some(name) = name
                    && (name == "Bash" || name.starts_with("mcp__"))
                {
                    calls.push((
                        name.to_owned(),
                        block.get("input").cloned().unwrap_or_default(),
                    ));
                }
            }
        }
        Ok(calls)
    }

    /// How many answers since `since` (ms since the epoch) call a tool whose name starts with
    /// `prefix`.
    pub fn tool_calls_since(&self, prefix: &str, since: i64) -> Result<u64, Error> {
        // `_` matches any character in LIKE: close enough for the names of tools.
        let pattern = format!("%\"name\":\"{prefix}%");
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM messages
             WHERE role = 'assistant' AND created_at >= ?2
               AND content LIKE ?1",
            params![pattern, since],
            |row| row.get(0),
        )?;
        Ok(u64::try_from(count).unwrap_or(0))
    }

    /// Records a change of the projection of the conversation, after the messages written so far.
    pub fn record_edit(&self, session_id: &str, edit: &ContextEdit) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO context_edits (session_id, after_messages, edit, created_at)
             VALUES (?1, (SELECT COUNT(*) FROM messages WHERE session_id = ?1) + ?4, ?2, ?3)",
            params![
                session_id,
                edit_json(edit),
                now_ms(),
                inherited(&self.conn, session_id)?
            ],
        )?;
        Ok(())
    }

    /// The context edits of a session in the order they were made, as the journal holds them. A
    /// resume replays them over the messages (`ResumedHistory::replay` in `tmrw-core`).
    pub fn context_edits(&self, session_id: &str) -> Result<Vec<JournaledEdit>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT after_messages, edit FROM context_edits WHERE session_id = ?1
             AND after_messages <= ?2 ORDER BY seq",
        )?;
        let chain = lineage(&self.conn, session_id)?;
        let mut edits = Vec::new();
        let mut position = 0_i64;
        for (segment, bound) in &chain {
            // A session the chain leaves at `bound` brings the edits made up to there.
            position += match *bound {
                i64::MAX => i64::MAX - position,
                bound => count_upto(&self.conn, segment, bound)?,
            };
            let rows = statement.query_map(params![segment, position], |row| {
                Ok(JournaledEdit {
                    after_messages: usize::try_from(row.get::<_, i64>(0)?).unwrap_or(usize::MAX),
                    json: row.get(1)?,
                })
            })?;
            for row in rows {
                edits.push(row?);
            }
        }
        Ok(edits)
    }

    /// Keeps the full text of a tool result the model was shown cut, and returns the number of
    /// its `output:<id>` reference.
    pub fn record_output(&self, session_id: &str, content: &str) -> Result<u64, Error> {
        self.conn.execute(
            "INSERT INTO tool_outputs (session_id, content, created_at) VALUES (?1, ?2, ?3)",
            params![session_id, content, now_ms()],
        )?;
        Ok(u64::try_from(self.conn.last_insert_rowid()).unwrap_or_default())
    }

    /// The full output `id` of a session, as it was kept. Another session's output is not
    /// found.
    pub fn output(&self, session_id: &str, id: u64) -> Result<Option<String>, Error> {
        // A branch reads the outputs of the sessions it came from.
        for (segment, _) in lineage(&self.conn, session_id)?.iter().rev() {
            let found = self
                .conn
                .query_row(
                    "SELECT content FROM tool_outputs WHERE seq = ?1 AND session_id = ?2",
                    params![i64::try_from(id).unwrap_or(i64::MAX), segment],
                    |row| row.get(0),
                )
                .optional()?;
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// Records the version of the system prompt the session was opened with.
    pub fn record_prompt_version(&self, session_id: &str, version: &str) -> Result<(), Error> {
        insert_prompt_version(&self.conn, session_id, version)
    }

    /// The versions of the system prompt a session was opened with, oldest first.
    pub fn prompt_versions(&self, session_id: &str) -> Result<Vec<String>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT version FROM prompt_versions WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map([session_id], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records what the prompt cache did on a call to the model.
    pub fn record_cache_turn(&self, session_id: &str, turn: &CacheTurn) -> Result<(), Error> {
        insert_cache_turn(&self.conn, session_id, turn)
    }

    /// Records what the cost model decided about the context, and returns its number: the one
    /// `own_edit(<id>)` names as the cause of the cache miss that follows a rewrite.
    pub fn record_decision(&self, session_id: &str, decision: &Decision) -> Result<u64, Error> {
        insert_decision(&self.conn, session_id, decision)?;
        Ok(u64::try_from(self.conn.last_insert_rowid()).unwrap_or_default())
    }

    /// The decisions of a session with their numbers, oldest first. A row that this version does
    /// not read (a decision of a later one) is left out.
    pub fn decisions(&self, session_id: &str) -> Result<Vec<(u64, Decision)>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT seq, decision FROM context_decisions WHERE session_id = ?1 ORDER BY seq",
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

    /// Records a security decision of a session.
    pub fn record_security(&self, session_id: &str, event: &SecurityEvent) -> Result<(), Error> {
        insert_security(&self.conn, session_id, event)
    }

    /// The security decisions of a session, oldest first. A row that this version does not read
    /// (a kind of a later one) is left out.
    pub fn security_events(&self, session_id: &str) -> Result<Vec<SecurityEvent>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT event FROM security_events WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map([session_id], |row| row.get::<_, String>(0))?;
        let mut events = Vec::new();
        for row in rows {
            if let Ok(event) = serde_json::from_str(&row?) {
                events.push(event);
            }
        }
        Ok(events)
    }

    /// The security decisions `query` asks for, across sessions, oldest first: what `tmrw audit`
    /// lists. A row that this version does not read is left out.
    pub fn audit(&self, query: &AuditQuery) -> Result<Vec<Audited>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT session_id, event, created_at FROM security_events
             WHERE (?1 IS NULL OR session_id LIKE ?1 || '%')
               AND (?2 IS NULL OR kind = ?2)
               AND (?3 IS NULL OR created_at >= ?3)
               AND (?4 IS NULL OR created_at < ?4)
             ORDER BY seq",
        )?;
        let rows = statement.query_map(
            params![query.session, query.kind, query.since_ms, query.until_ms],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )?;
        let mut found = Vec::new();
        for row in rows {
            let (session_id, json, at_ms) = row?;
            if let Ok(event) = serde_json::from_str(&json) {
                found.push(Audited {
                    session_id,
                    at_ms,
                    event,
                });
            }
        }
        Ok(found)
    }

    /// The permission mode `session` was in at `at_ms` (milliseconds since the epoch), if it
    /// recorded one by then: what `/rewind` takes back.
    pub fn permission_mode_at(
        &self,
        session_id: &str,
        at_ms: i64,
    ) -> Result<Option<String>, Error> {
        for (segment, _) in lineage(&self.conn, session_id)?.iter().rev() {
            let mode = self
                .conn
                .query_row(
                    "SELECT mode FROM permission_modes WHERE session_id = ?1 AND created_at <= ?2
                     ORDER BY seq DESC LIMIT 1",
                    params![segment, at_ms],
                    |row| row.get(0),
                )
                .optional()?;
            if mode.is_some() {
                return Ok(mode);
            }
        }
        Ok(None)
    }

    /// The permission mode `session` was last in, if it recorded one.
    pub fn permission_mode(&self, session_id: &str) -> Result<Option<String>, Error> {
        // A branch without a mode of its own is in the one its source was left in.
        for (segment, _) in lineage(&self.conn, session_id)?.iter().rev() {
            let mode = self
                .conn
                .query_row(
                    "SELECT mode FROM permission_modes WHERE session_id = ?1
                     ORDER BY seq DESC LIMIT 1",
                    [segment],
                    |row| row.get(0),
                )
                .optional()?;
            if mode.is_some() {
                return Ok(mode);
            }
        }
        Ok(None)
    }

    /// The cache turns of a session, oldest first. A cause this version does not know reads as
    /// `unknown`.
    pub fn cache_turns(&self, session_id: &str) -> Result<Vec<CacheTurn>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT read_tokens, written_tokens, written_1h_tokens, input_tokens, miss, idle_secs
             FROM cache_turns WHERE session_id = ?1 ORDER BY seq",
        )?;
        let tokens = |row: &rusqlite::Row<'_>, at| -> rusqlite::Result<u64> {
            Ok(u64::try_from(row.get::<_, i64>(at)?).unwrap_or(0))
        };
        let rows = statement.query_map([session_id], |row| {
            let miss = row.get::<_, Option<String>>(4)?;
            Ok(CacheTurn {
                read: tokens(row, 0)?,
                written: tokens(row, 1)?,
                written_1h: tokens(row, 2)?,
                input: tokens(row, 3)?,
                miss: miss.map(|cause| {
                    serde_json::from_value(serde_json::Value::String(cause))
                        .unwrap_or(MissCause::Unknown)
                }),
                idle_secs: row
                    .get::<_, Option<i64>>(5)?
                    .and_then(|secs| u64::try_from(secs).ok()),
                // Not journaled: the ledger works it out again when the session resumes.
                reprocessed: 0,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The folders the sessions ran in, subagents left out: the projects the journal knows.
    pub fn session_folders(&self) -> Result<Vec<String>, Error> {
        let mut statement = self
            .conn
            .prepare("SELECT DISTINCT cwd FROM sessions WHERE parent_id IS NULL ORDER BY cwd")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The session of `cwd` that received the most recent message. Subagent sessions are not
    /// candidates: resuming one would drop the conversation that launched it.
    pub fn latest_session(&self, cwd: &str) -> Result<Option<String>, Error> {
        // The sessions of `cwd` through their index, then the last message of each through
        // `messages_by_session`: no scan of the whole journal.
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM (
                     SELECT s.id, (SELECT MAX(m.seq) FROM messages m WHERE m.session_id = s.id)
                         AS last
                     FROM sessions s WHERE s.cwd = ?1 AND s.parent_id IS NULL
                 ) WHERE last IS NOT NULL ORDER BY last DESC LIMIT 1",
                [cwd],
                |row| row.get(0),
            )
            .optional()?)
    }
}

/// A skill invoked in a session, by the `Skill` tool or by `/name`, as `/skill-doctor` counts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillInvocation {
    pub session_id: String,
    /// The working directory of the session.
    pub cwd: String,
    pub skill: String,
    /// When, in milliseconds since the epoch.
    pub at_ms: i64,
    /// About the tokens of the messages from the invocation to the end of its turn, at four
    /// characters a token; counted only for the invocations since the `tokens_since` of the
    /// query, else 0.
    pub tokens: u64,
}

/// The skills a journaled message invokes: the `Skill` calls of an answer, the `/name` frame of
/// a prompt.
fn invoked_skills(role: &str, content: &str) -> Vec<String> {
    let Ok(serde_json::Value::Array(blocks)) = serde_json::from_str(content) else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter_map(|block| match role {
            "assistant" => (block.get("type")?.as_str()? == "tool_use"
                && block.get("name")?.as_str()? == "Skill")
                .then(|| block.pointer("/input/skill")?.as_str().map(str::to_owned))
                .flatten(),
            _ => {
                let text = block.get("text")?.as_str()?;
                let name = text
                    .split_once("<command-name>/")?
                    .1
                    .split_once("</command-name>")?
                    .0;
                Some(name.to_owned())
            }
        })
        .collect()
}

/// What a session picker shows of a session of a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    /// When the session received its last message, in milliseconds since the epoch.
    pub last_message_ms: i64,
    /// The first user messages, as the JSON array of their `text` blocks: the context message
    /// comes first when the session has one, then the first prompt. Enough to find a title; the
    /// images and the tool results of a message are not read.
    pub opening: Vec<String>,
    /// The name the person gave it (`--name`, `/rename`), the last one.
    pub custom_title: Option<String>,
    /// The title the small model gave it after its first prompt.
    pub ai_title: Option<String>,
    /// The number of the pull request the session is linked to, the last one.
    pub pr: Option<i64>,
}

impl SessionSummary {
    /// Its title: the name it was given, the small model's, or its first prompt, cut at 80
    /// characters.
    pub fn title(&self) -> String {
        let first = || {
            let blocks: Vec<serde_json::Value> = serde_json::from_str(self.opening.last()?).ok()?;
            Some(blocks.first()?["text"].as_str()?.to_owned())
        };
        let text = self
            .custom_title
            .clone()
            .or_else(|| self.ai_title.clone())
            .or_else(first)
            .unwrap_or_else(|| "Untitled".to_owned());
        text.chars().take(80).collect()
    }
}

/// A prompt the person typed, as ↑ and Ctrl+R find it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedPrompt {
    pub text: String,
    /// The directory it was typed in.
    pub cwd: String,
    /// When, in milliseconds since the epoch.
    pub at_ms: i64,
}

/// Who named a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TitleKind {
    /// The person: `--name`, `/rename`, `/clear <name>`, `/branch <name>`.
    Custom,
    /// The small model, after the first prompt.
    Ai,
}

impl TitleKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Custom => "custom",
            Self::Ai => "ai",
        }
    }
}

/// How many user messages of a session [`Journal::recent_sessions`] reads to find its title.
const OPENING: i64 = 3;

impl Journal {
    /// How many sessions of `cwd` moved since `since_ms` (subagents left out), and what their
    /// calls to the model cost since then, in millionths of a dollar.
    pub fn activity_since(&self, cwd: &str, since_ms: i64) -> Result<(u64, u64), Error> {
        let sessions = self.conn.query_row(
            "SELECT COUNT(*) FROM sessions s WHERE s.cwd = ?1 AND s.parent_id IS NULL
             AND (SELECT MAX(m.created_at) FROM messages m WHERE m.session_id = s.id) >= ?2",
            params![cwd, since_ms],
            |row| row.get::<_, i64>(0),
        )?;
        let cost = self.conn.query_row(
            "SELECT COALESCE(SUM(u.cost_micro_usd), 0) FROM turn_usage u
             JOIN sessions s ON s.id = u.session_id
             WHERE s.cwd = ?1 AND u.created_at >= ?2",
            params![cwd, since_ms],
            |row| row.get::<_, i64>(0),
        )?;
        Ok((
            u64::try_from(sessions).unwrap_or(0),
            u64::try_from(cost).unwrap_or(0),
        ))
    }

    /// The sessions of `cwd` that hold messages, most recently active first, at most `limit`.
    /// Subagent sessions are left out, as for [`Journal::latest_session`].
    pub fn recent_sessions(&self, cwd: &str, limit: usize) -> Result<Vec<SessionSummary>, Error> {
        let mut sessions = self.conn.prepare(
            "SELECT id, last, last_ms,
                    (SELECT t.title FROM session_titles t WHERE t.session_id = id
                     AND t.kind = 'custom' ORDER BY t.seq DESC LIMIT 1),
                    (SELECT t.title FROM session_titles t WHERE t.session_id = id
                     AND t.kind = 'ai' ORDER BY t.seq DESC LIMIT 1),
                    (SELECT p.number FROM session_prs p WHERE p.session_id = id
                     ORDER BY p.seq DESC LIMIT 1)
             FROM (
                 SELECT s.id AS id,
                        (SELECT MAX(m.seq) FROM messages m WHERE m.session_id = s.id) AS last,
                        (SELECT m.created_at FROM messages m WHERE m.session_id = s.id
                         ORDER BY m.seq DESC LIMIT 1) AS last_ms
                 FROM sessions s WHERE s.cwd = ?1 AND s.parent_id IS NULL
                      AND s.archived_at IS NULL
             ) WHERE last IS NOT NULL ORDER BY last DESC LIMIT ?2",
        )?;
        // Only the `text` blocks leave SQLite: the base64 of an image, or a large tool result, is
        // never copied into the process for a title. A row that is not JSON is left out.
        let mut opening = self.conn.prepare(
            "SELECT (SELECT json_group_array(json(b.value)) FROM json_each(m.content) b
                     WHERE json_extract(b.value, '$.type') = 'text')
             FROM messages m
             WHERE m.session_id = ?1 AND m.role = 'user' AND json_valid(m.content)
             ORDER BY m.seq LIMIT ?2",
        )?;
        let rows = sessions.query_map(params![cwd, limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<i64>>(5)?,
            ))
        })?;
        let mut found = Vec::new();
        for row in rows {
            let (id, last_message_ms, custom_title, ai_title, pr) = row?;
            let opening = opening
                .query_map(params![id, OPENING], |row| row.get::<_, String>(0))?
                .collect::<Result<_, _>>()?;
            found.push(SessionSummary {
                id,
                last_message_ms,
                opening,
                custom_title,
                ai_title,
                pr,
            });
        }
        Ok(found)
    }

    /// Keeps a prompt the person typed in `cwd`, for ↑ and Ctrl+R.
    pub fn record_typed_prompt(
        &self,
        cwd: &str,
        session_id: &str,
        text: &str,
    ) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO typed_prompts (cwd, session_id, text, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![cwd, session_id, text, now_ms()],
        )?;
        Ok(())
    }

    /// The prompts typed in `cwd`, or in any directory when `None`, newest first, at most `limit`.
    pub fn typed_prompts(
        &self,
        cwd: Option<&str>,
        limit: usize,
    ) -> Result<Vec<TypedPrompt>, Error> {
        let mut statement = self.conn.prepare_cached(
            "SELECT text, cwd, created_at FROM typed_prompts WHERE ?1 IS NULL OR cwd = ?1
             ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![cwd, limit as i64], |row| {
            Ok(TypedPrompt {
                text: row.get(0)?,
                cwd: row.get(1)?,
                at_ms: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Names the session: the last name of a kind is the one that counts.
    pub fn record_title(
        &self,
        session_id: &str,
        kind: TitleKind,
        title: &str,
    ) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO session_titles (session_id, kind, title, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![session_id, kind.as_str(), title, now_ms()],
        )?;
        Ok(())
    }

    /// The last title of `kind` the session was given.
    pub fn title(&self, session_id: &str, kind: TitleKind) -> Result<Option<String>, Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT title FROM session_titles WHERE session_id = ?1 AND kind = ?2
                 ORDER BY seq DESC LIMIT 1",
                params![session_id, kind.as_str()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// The most recently active session of `cwd` whose name, or else whose title, holds `term`
    /// (case ignored): `-r <part of the name>`, as Claude Code.
    pub fn session_named(&self, cwd: &str, term: &str) -> Result<Option<String>, Error> {
        let term = term.trim().to_lowercase();
        if term.is_empty() {
            return Ok(None);
        }
        let sessions = self.recent_sessions(cwd, 1000)?;
        let holds = |title: &Option<String>| {
            title
                .as_deref()
                .is_some_and(|title| title.to_lowercase().contains(&term))
        };
        Ok(sessions
            .iter()
            .find(|session| holds(&session.custom_title))
            .or_else(|| sessions.iter().find(|session| holds(&session.ai_title)))
            .map(|session| session.id.clone()))
    }
}

/// How long a connection waits for another one to release the journal. Writes are short, but
/// on a machine that runs many processes at once a lock can wait its turn for seconds: 5 s let
/// opens fail with « database is locked » under heavy load (#161), so a run waits rather than dies.
const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// The pull request or merge request URLs a tool result ends with: what `gh pr create` and
/// `glab mr create` print, which links the session to the PR, as Claude Code does.
fn pull_request_urls(content: &str) -> Vec<String> {
    if !content.contains("tool_result")
        || !(content.contains("/pull/") || content.contains("/merge_requests/"))
    {
        return Vec::new();
    }
    let Ok(blocks) = serde_json::from_str::<Vec<serde_json::Value>>(content) else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter(|block| block["type"] == "tool_result" && block["is_error"] != true)
        .filter_map(|block| match &block["content"] {
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Array(parts) => parts
                .iter()
                .find_map(|part| part["text"].as_str().map(str::to_owned)),
            _ => None,
        })
        .filter_map(|text| {
            text.lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .map(str::to_owned)
        })
        .map(|line| line.trim().to_owned())
        .filter(|line| line.starts_with("https://") && !line.contains(char::is_whitespace))
        .filter(|line| pull_request_number(line).is_some())
        .collect()
}

/// The number at the end of a `…/pull/<n>` or `…/merge_requests/<n>` URL.
fn pull_request_number(url: &str) -> Option<i64> {
    let (_, tail) = url
        .split_once("/pull/")
        .or_else(|| url.split_once("/merge_requests/"))?;
    tail.trim_end_matches('/').parse().ok()
}

/// A connection with the schema migrated. WAL with `synchronous = NORMAL`: a commit survives
/// the process being killed; only a power loss may take the last ones.
fn connect(path: &Path) -> Result<Connection, Error> {
    assert!(
        !TestRun::detect().is_some_and(|run| run.forbids(path)),
        "a test opened the user's own journal {}: give it a temporary HOME or XDG_DATA_HOME",
        path.display()
    );
    if let Some(dir) = path.parent() {
        create_private_dir(dir)?;
    }
    let mut conn = Connection::open(path)?;
    restrict_file(path)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    enable_wal(&conn)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.execute_batch(SCHEMA)?;
    conn.execute_batch(work::SCHEMA)?;
    conn.execute_batch(inbox::SCHEMA)?;
    conn.execute_batch(route::SCHEMA)?;
    conn.execute_batch(stagnation::SCHEMA)?;
    conn.execute_batch(share::SCHEMA)?;
    conn.execute_batch(artifact::SCHEMA)?;
    conn.execute_batch(graph::SCHEMA)?;
    conn.execute_batch(mission::SCHEMA)?;
    conn.execute_batch(workflow::SCHEMA)?;
    conn.execute_batch(routine::SCHEMA)?;
    migrate(&mut conn)?;
    Ok(conn)
}

/// Switches the journal to WAL, which stays in the file. A new or old journal is not in WAL yet:
/// the switch reads its header, then takes the write lock, and SQLite answers `SQLITE_BUSY`
/// at once, without the busy timeout, to a connection that another one beat to it (two processes
/// that start together, or a thread and the writer). So the switch is retried until the timeout.
fn enable_wal(conn: &Connection) -> Result<(), Error> {
    let deadline = Instant::now() + BUSY_TIMEOUT;
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == ErrorCode::DatabaseBusy && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            done => return Ok(done?),
        }
    }
}

/// In one transaction that takes the write lock first: a process that starts meanwhile waits
/// for it, then reads the version the first one left, rather than adding a column twice.
fn migrate(conn: &mut Connection) -> Result<(), Error> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let conn: &Connection = &tx;
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version < 2 {
        let has_parent = conn
            .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'parent_id'")?
            .exists([])?;
        if !has_parent {
            conn.execute("ALTER TABLE sessions ADD COLUMN parent_id TEXT", [])?;
        }
        conn.pragma_update(None, "user_version", 2)?;
    }
    if version < 3 {
        let has_account = conn
            .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'account'")?
            .exists([])?;
        if !has_account {
            conn.execute("ALTER TABLE sessions ADD COLUMN account TEXT", [])?;
        }
        conn.pragma_update(None, "user_version", 3)?;
    }
    if version < 4 {
        // `context_edits` is created with the schema.
        conn.pragma_update(None, "user_version", 4)?;
    }
    if version < 5 {
        // `tool_outputs` is created with the schema.
        conn.pragma_update(None, "user_version", 5)?;
    }
    if version < 6 {
        // `cache_turns` is created with the schema.
        conn.pragma_update(None, "user_version", 6)?;
    }
    if version < 7 {
        // `context_decisions` is created with the schema.
        conn.pragma_update(None, "user_version", 7)?;
    }
    if version < 8 {
        // `prompt_versions` is created with the schema.
        conn.pragma_update(None, "user_version", 8)?;
    }
    if version < 9 {
        // `security_events` is created with the schema.
        conn.pragma_update(None, "user_version", 9)?;
    }
    if version < 10 {
        // `subagent_ends` is created with the schema.
        conn.pragma_update(None, "user_version", 10)?;
    }
    if version < 11 {
        // `permission_modes` is created with the schema.
        conn.pragma_update(None, "user_version", 11)?;
    }
    if version < 12 {
        // `session_titles` is created with the schema.
        conn.pragma_update(None, "user_version", 12)?;
    }
    if version < 13 {
        for column in ["forked_from TEXT", "fork_seq INTEGER"] {
            let name = column.split(' ').next().unwrap_or_default();
            let has = conn
                .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = ?1")?
                .exists([name])?;
            if !has {
                conn.execute(&format!("ALTER TABLE sessions ADD COLUMN {column}"), [])?;
            }
        }
        conn.pragma_update(None, "user_version", 13)?;
    }
    if version < 14 {
        // `typed_prompts` is created with the schema.
        conn.pragma_update(None, "user_version", 14)?;
    }
    if version < 15 {
        // The tables of the work are created with the schema.
        conn.pragma_update(None, "user_version", 15)?;
    }
    if version < 16 {
        // `decisions` is created with the schema.
        conn.pragma_update(None, "user_version", 16)?;
    }
    if version < 17 {
        // The tables of the Router are created with the schema.
        conn.pragma_update(None, "user_version", 17)?;
    }
    if version < 18 {
        // `stagnations` is created with the schema.
        conn.pragma_update(None, "user_version", 18)?;
    }
    if version < 19 {
        // The tables of the task graph are created with the schema.
        conn.pragma_update(None, "user_version", 19)?;
    }
    if version < 20 {
        // The tables of the mission registry and ledger are created with the schema.
        conn.pragma_update(None, "user_version", 20)?;
    }
    if version < 21 {
        for column in [
            "step",
            "system_tokens",
            "instructions_tokens",
            "tools_tokens",
            "history_tokens",
            "tool_output_tokens",
        ] {
            let has = conn
                .prepare("SELECT 1 FROM pragma_table_info('turn_usage') WHERE name = ?1")?
                .exists([column])?;
            if !has {
                conn.execute(
                    &format!(
                        "ALTER TABLE turn_usage ADD COLUMN {column} INTEGER NOT NULL DEFAULT 0"
                    ),
                    [],
                )?;
            }
        }
        conn.pragma_update(None, "user_version", 21)?;
    }
    if version < 22 {
        let has = conn
            .prepare("SELECT 1 FROM pragma_table_info('sessions') WHERE name = 'archived_at'")?
            .exists([])?;
        if !has {
            conn.execute("ALTER TABLE sessions ADD COLUMN archived_at INTEGER", [])?;
        }
        conn.pragma_update(None, "user_version", 22)?;
    }
    if version < 23 {
        let has = conn
            .prepare(
                "SELECT 1 FROM pragma_table_info('turn_usage') WHERE name = 'reasoning_tokens'",
            )?
            .exists([])?;
        if !has {
            conn.execute(
                "ALTER TABLE turn_usage ADD COLUMN reasoning_tokens INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        conn.pragma_update(None, "user_version", 23)?;
    }
    // `session_prs` is created with the schema.
    // `--continue` looks the sessions of a directory up, without the subagents.
    conn.execute(
        "CREATE INDEX IF NOT EXISTS sessions_by_cwd ON sessions(cwd, parent_id)",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

/// Inserts a prompt version: what [`Journal::record_prompt_version`] and the writer thread both
/// do.
fn insert_prompt_version(conn: &Connection, session_id: &str, version: &str) -> Result<(), Error> {
    conn.prepare_cached(
        "INSERT INTO prompt_versions (session_id, version, created_at) VALUES (?1, ?2, ?3)",
    )?
    .execute(params![session_id, version, now_ms()])?;
    Ok(())
}

/// Inserts a permission mode, after the messages `session_id` has committed.
fn insert_permission_mode(conn: &Connection, session_id: &str, mode: &str) -> Result<(), Error> {
    conn.prepare_cached(
        "INSERT INTO permission_modes (session_id, after_messages, mode, created_at)
         VALUES (?1, (SELECT COUNT(*) FROM messages WHERE session_id = ?1) + ?4, ?2, ?3)",
    )?
    .execute(params![
        session_id,
        mode,
        now_ms(),
        inherited(conn, session_id)?
    ])?;
    Ok(())
}

/// The sessions whose messages `id` reads, the first one first, each with the last `seq` it
/// brings: `i64::MAX` for `id` itself, the fork point for the sessions it branched from.
fn lineage(conn: &Connection, id: &str) -> Result<Vec<(String, i64)>, Error> {
    /// More branches of branches than anyone makes: a loop in the journal stops here.
    const DEEPEST: usize = 256;
    let mut chain = vec![(id.to_owned(), i64::MAX)];
    let mut statement =
        conn.prepare_cached("SELECT forked_from, fork_seq FROM sessions WHERE id = ?1")?;
    while chain.len() < DEEPEST {
        let current = &chain[chain.len() - 1].0;
        let parent = statement
            .query_row([current], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                ))
            })
            .optional()?;
        match parent {
            Some((Some(from), Some(seq))) => chain.push((from, seq)),
            _ => break,
        }
    }
    chain.reverse();
    Ok(chain)
}

/// The messages of `session` up to `bound`.
fn count_upto(conn: &Connection, session: &str, bound: i64) -> Result<i64, Error> {
    Ok(conn
        .prepare_cached("SELECT COUNT(*) FROM messages WHERE session_id = ?1 AND seq <= ?2")?
        .query_row(params![session, bound], |row| row.get(0))?)
}

/// The messages a branch reads from the sessions it came from: what its positions start after.
pub(crate) fn inherited(conn: &Connection, id: &str) -> Result<i64, Error> {
    let chain = lineage(conn, id)?;
    let mut count = 0;
    for (segment, bound) in &chain[..chain.len() - 1] {
        count += count_upto(conn, segment, *bound)?;
    }
    Ok(count)
}

/// Inserts a cache turn: what [`Journal::record_cache_turn`] and the writer thread both do.
fn insert_cache_turn(conn: &Connection, session_id: &str, turn: &CacheTurn) -> Result<(), Error> {
    let count = |tokens: u64| i64::try_from(tokens).unwrap_or(i64::MAX);
    conn.prepare_cached(
        "INSERT INTO cache_turns (session_id, read_tokens, written_tokens, written_1h_tokens,
             input_tokens, miss, idle_secs, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?
    .execute(params![
        session_id,
        count(turn.read),
        count(turn.written),
        count(turn.written_1h),
        count(turn.input),
        turn.miss.map(|cause| cause.to_string()),
        turn.idle_secs.map(count),
        now_ms()
    ])?;
    Ok(())
}

/// Inserts a decision: what [`Journal::record_decision`] and the writer thread both do.
fn insert_decision(conn: &Connection, session_id: &str, decision: &Decision) -> Result<(), Error> {
    conn.prepare_cached(
        "INSERT INTO context_decisions (session_id, decision, created_at) VALUES (?1, ?2, ?3)",
    )?
    .execute(params![
        session_id,
        capped(serde_json::to_string(decision).expect("a decision is plain data")),
        now_ms()
    ])?;
    Ok(())
}

/// Inserts the end of a subagent's run, under its status: what [`Journal::record_subagent_end`]
/// and the writer thread both do.
fn insert_subagent_end(
    conn: &Connection,
    session_id: &str,
    end: &SubagentEnd,
) -> Result<(), Error> {
    conn.prepare_cached(
        "INSERT INTO subagent_ends (session_id, status, end_state, created_at)
         VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![
        session_id,
        end.status(),
        capped(serde_json::to_string(end).expect("the end of a subagent is plain data")),
        now_ms()
    ])?;
    Ok(())
}

/// What `tmrw audit` asks the journal for: every filter left out lets everything through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuditQuery {
    session: Option<String>,
    kind: Option<String>,
    since_ms: Option<i64>,
    until_ms: Option<i64>,
}

impl AuditQuery {
    /// The decisions of the sessions whose id starts with `session`.
    #[must_use]
    pub fn session(self, session: &str) -> Self {
        Self {
            session: Some(session.to_owned()),
            ..self
        }
    }

    /// The decisions of one kind (`judge`, `refused`…).
    #[must_use]
    pub fn kind(self, kind: &str) -> Self {
        Self {
            kind: Some(kind.to_owned()),
            ..self
        }
    }

    /// The decisions taken at `since_ms` or later, before `until_ms` (Unix milliseconds).
    #[must_use]
    pub fn between(self, since_ms: Option<i64>, until_ms: Option<i64>) -> Self {
        Self {
            since_ms,
            until_ms,
            ..self
        }
    }
}

/// A security decision as the journal keeps it: its session and when it was taken.
#[derive(Debug, Clone, PartialEq)]
pub struct Audited {
    pub session_id: String,
    /// Unix milliseconds.
    pub at_ms: i64,
    pub event: SecurityEvent,
}

/// Inserts a security decision, under its kind: what [`Journal::record_security`] and the writer
/// thread both do.
fn insert_security(
    conn: &Connection,
    session_id: &str,
    event: &SecurityEvent,
) -> Result<(), Error> {
    let event = serde_json::to_value(event).expect("a security event is plain data");
    conn.prepare_cached(
        "INSERT INTO security_events (session_id, kind, event, created_at)
         VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![
        session_id,
        event["kind"].as_str().unwrap_or_default(),
        capped(event.to_string()),
        now_ms()
    ])?;
    Ok(())
}

/// The most bytes of the JSON of one event row (decisions, security events, ends of subagents).
const MAX_EVENT_BYTES: usize = 64 * 1024;
/// How much of an event over the cap its stub keeps.
const STUB_HEAD_BYTES: usize = 2048;

/// `json` as it is, or, over `MAX_EVENT_BYTES`, a JSON stub with its size and its head.
pub(crate) fn capped(json: String) -> String {
    if json.len() <= MAX_EVENT_BYTES {
        return json;
    }
    let mut end = STUB_HEAD_BYTES;
    while !json.is_char_boundary(end) {
        end -= 1;
    }
    serde_json::json!({ "truncated": true, "bytes": json.len(), "head": &json[..end] }).to_string()
}

/// The JSON an edit is stored as.
fn edit_json(edit: &ContextEdit) -> String {
    serde_json::to_string(edit).expect("an edit is plain data")
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::System => "system",
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(unix)]
fn restrict_file(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_file(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// A run of the tests of the workspace, which must never write the user's own journal: the process
/// is a cargo test binary (`target/<profile>/deps/`), or was started by one.
struct TestRun {
    home: PathBuf,
}

impl TestRun {
    fn detect() -> Option<Self> {
        let test_binary = |exe: std::io::Result<PathBuf>| {
            exe.is_ok_and(|exe| {
                exe.parent().and_then(Path::file_name) == Some("deps".as_ref())
                    && exe
                        .ancestors()
                        .any(|dir| dir.file_name() == Some("target".as_ref()))
            })
        };
        let parent = std::os::unix::process::parent_id();
        if !test_binary(std::env::current_exe())
            && !test_binary(std::fs::read_link(format!("/proc/{parent}/exe")))
        {
            return None;
        }
        Some(Self { home: user_home()? })
    }

    fn forbids(&self, path: &Path) -> bool {
        path.starts_with(self.home.join(".local/share/tmrw"))
    }
}

/// The home of the user running the process from `/etc/passwd`, whatever `HOME` says.
fn user_home() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata("/proc/self").ok()?.uid().to_string();
    std::fs::read_to_string("/etc/passwd")
        .ok()?
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>())
        .find(|fields| fields.len() > 5 && fields[2] == uid)
        .map(|fields| PathBuf::from(fields[5]))
}
