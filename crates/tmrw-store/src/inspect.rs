//! `tmrw db`: the journal read as it is, on a connection that cannot write.

use std::path::Path;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};

use crate::{BUSY_TIMEOUT, Error, Journal};

/// What `tmrw db check` reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Health {
    /// The lines of `PRAGMA integrity_check`: `ok` alone when the file is sound.
    pub integrity: Vec<String>,
    /// `user_version`, the version of the schema.
    pub version: i64,
    /// The size of the file, its WAL apart.
    pub bytes: u64,
    pub sessions: u64,
}

impl Journal {
    /// Opens the journal at `path` read only, without creating or migrating anything.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self, Error> {
        let conn = Connection::open_with_flags(
            path.as_ref(),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "query_only", true)?;
        Ok(Self { conn })
    }

    /// Checks the file, and says its schema version, its size and how many sessions it holds.
    pub fn health(&self, path: &Path) -> Result<Health, Error> {
        let mut statement = self.conn.prepare("PRAGMA integrity_check")?;
        let integrity = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<_, _>>()?;
        Ok(Health {
            integrity,
            version: self
                .conn
                .pragma_query_value(None, "user_version", |row| row.get(0))?,
            bytes: std::fs::metadata(path)?.len(),
            sessions: self
                .conn
                .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as u64,
        })
    }

    /// Runs `sql` and hands each row to `each` as a JSON object, columns by name. The connection
    /// is read only: a statement that writes fails.
    pub fn query_rows(&self, sql: &str, mut each: impl FnMut(Value)) -> Result<(), Error> {
        let mut statement = self.conn.prepare(sql)?;
        let names: Vec<String> = statement
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let mut object = Map::new();
            for (index, name) in names.iter().enumerate() {
                let value = match row.get_ref(index)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => Value::from(n),
                    ValueRef::Real(x) => Value::from(x),
                    ValueRef::Text(text) => Value::from(String::from_utf8_lossy(text)),
                    ValueRef::Blob(bytes) => Value::from(
                        bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>(),
                    ),
                };
                object.insert(name.clone(), value);
            }
            each(Value::Object(object));
        }
        Ok(())
    }
}
