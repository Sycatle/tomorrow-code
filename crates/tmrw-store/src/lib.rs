//! Append-only SQLite journal, projections, work items and metrics (ADR 0003, 0009).
//!
//! Tranche 1 keeps the sessions and their messages, enough to resume one; the writer thread,
//! secret masking and retention come with tranche 2.

mod repair;

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use tmrw_provider::{AccountSwitch, ContentBlock, Message, Role};

pub use repair::{INTERRUPTED, repair};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("journal I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("journal database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("journal content: {0}")]
    Json(#[from] serde_json::Error),
}

/// Rows are only ever inserted: triggers abort any `UPDATE` or `DELETE`. The schema version is
/// `user_version`; a migration adds tables or columns and never rewrites rows. Version 2 adds
/// `sessions.parent_id`, the session that launched a subagent. Version 3 adds `sessions.account`,
/// the account the session started on, and `account_switches`, the moves to another account of
/// the same provider when a subscription window ran out.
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
        let path = path.as_ref();
        if let Some(dir) = path.parent() {
            create_private_dir(dir)?;
        }
        let conn = Connection::open(path)?;
        restrict_file(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA)?;
        migrate(&conn)?;
        Ok(Self { conn })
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

    pub fn append(&self, session_id: &str, message: &Message) -> Result<(), Error> {
        let role = match message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        self.conn.execute(
            "INSERT INTO messages (session_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                session_id,
                role,
                serde_json::to_string(&message.content)?,
                now_ms()
            ],
        )?;
        Ok(())
    }

    /// The messages of a session in the order they were appended, as the journal holds them: a
    /// session killed mid-call has a `tool_use` without its `tool_result`. Run them through
    /// [`repair`] before sending them to a model.
    pub fn messages(&self, session_id: &str) -> Result<Vec<Message>, Error> {
        let mut statement = self
            .conn
            .prepare("SELECT role, content FROM messages WHERE session_id = ?1 ORDER BY seq")?;
        let rows = statement.query_map([session_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        rows.map(|row| {
            let (role, content) = row?;
            Ok(Message {
                role: if role == "assistant" {
                    Role::Assistant
                } else {
                    Role::User
                },
                content: serde_json::from_str::<Vec<ContentBlock>>(&content)?,
            })
        })
        .collect()
    }

    /// The session of `cwd` that received the most recent message. Subagent sessions are not
    /// candidates: resuming one would drop the conversation that launched it.
    pub fn latest_session(&self, cwd: &str) -> Result<Option<String>, Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT m.session_id FROM messages m JOIN sessions s ON s.id = m.session_id
                 WHERE s.cwd = ?1 AND s.parent_id IS NULL ORDER BY m.seq DESC LIMIT 1",
                [cwd],
                |row| row.get(0),
            )
            .optional()?)
    }
}

fn migrate(conn: &Connection) -> Result<(), Error> {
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
    Ok(())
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
