//! The journal records of a session and of its subsessions, as one value that travels between
//! two daemons. Every row keeps its columns by name; the sequence numbers are the target's own.

use rusqlite::types::{Value as Sql, ValueRef};
use serde_json::{Map, Value, json};

use crate::{Error, Journal};

/// The version of the package format; a package of another version is refused.
pub const PACKAGE_VERSION: u64 = 1;

/// The tables whose rows belong to one session, by their `session_id`.
const SESSION_TABLES: [&str; 12] = [
    "messages",
    "account_switches",
    "context_edits",
    "tool_outputs",
    "cache_turns",
    "prompt_versions",
    "context_decisions",
    "security_events",
    "subagent_ends",
    "permission_modes",
    "session_titles",
    "session_prs",
];

type Row = Map<String, Value>;

/// The records of a session and of its subsessions, table by table, the sessions first.
pub struct SessionPackage {
    root: String,
    tables: Vec<(String, Vec<Row>)>,
}

impl SessionPackage {
    /// The id of the session the package was made for.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// The working directory of the root session.
    pub fn cwd(&self) -> Option<&str> {
        self.tables
            .first()?
            .1
            .iter()
            .find(|row| row["id"] == self.root)?["cwd"]
            .as_str()
    }

    /// Moves the sessions that worked in `from` to `to`.
    pub fn move_cwd(&mut self, from: &str, to: &str) {
        for row in self.tables.iter_mut().flat_map(|(_, rows)| rows.iter_mut()) {
            if row.get("cwd").and_then(Value::as_str) == Some(from) {
                row.insert("cwd".to_owned(), json!(to));
            }
        }
    }

    /// Runs `mask` on the text of every record, which keeps its shape.
    pub fn mask(&mut self, mask: impl Fn(&mut String) -> usize) -> usize {
        let mut count = 0;
        for row in self.tables.iter_mut().flat_map(|(_, rows)| rows.iter_mut()) {
            for value in row.values_mut() {
                if let Value::String(text) = value {
                    count += mask(text);
                }
            }
        }
        count
    }

    /// The JSON text of the package.
    pub fn to_json(&self) -> String {
        let tables: Map<String, Value> = self
            .tables
            .iter()
            .map(|(name, rows)| (name.clone(), json!(rows)))
            .collect();
        json!({"tmrw_package": PACKAGE_VERSION, "root": self.root, "tables": tables}).to_string()
    }

    /// Reads a package.
    ///
    /// # Errors
    /// The version is not known, or the text is not a package.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        match value["tmrw_package"].as_u64() {
            Some(PACKAGE_VERSION) => {}
            other => return Err(format!("package version {other:?} is not known")),
        }
        let root = value["root"].as_str().ok_or("no root session")?.to_owned();
        let tables = value["tables"].as_object().ok_or("no tables")?;
        let mut read = Vec::new();
        for name in std::iter::once("sessions").chain(SESSION_TABLES) {
            let rows = tables
                .get(name)
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| row.as_object().cloned())
                        .collect()
                })
                .unwrap_or_default();
            read.push((name.to_owned(), rows));
        }
        Ok(Self { root, tables: read })
    }
}

impl Journal {
    /// The records of the session `id` and of its subsessions, or `None` when it is unknown.
    pub fn export_package(&self, id: &str) -> Result<Option<SessionPackage>, Error> {
        if !self.has_session(id)? {
            return Ok(None);
        }
        let mut ids = vec![id.to_owned()];
        let mut next = 0;
        while let Some(parent) = ids.get(next).cloned() {
            ids.extend(self.children(&parent)?);
            next += 1;
        }
        let mut tables = vec![("sessions".to_owned(), self.rows("sessions", "id", &ids)?)];
        for table in SESSION_TABLES {
            tables.push((table.to_owned(), self.rows(table, "session_id", &ids)?));
        }
        Ok(Some(SessionPackage {
            root: id.to_owned(),
            tables,
        }))
    }

    /// Writes the records of the package; false when its root session is already here.
    pub fn import_package(&self, package: &SessionPackage) -> Result<bool, Error> {
        if self.has_session(&package.root)? {
            return Ok(false);
        }
        let transaction = self.conn.unchecked_transaction()?;
        for (table, rows) in &package.tables {
            let known = self.columns(table)?;
            for row in rows {
                let columns: Vec<&String> = row.keys().filter(|key| known.contains(key)).collect();
                let marks = vec!["?"; columns.len()].join(",");
                let names = columns
                    .iter()
                    .map(|c| c.as_str())
                    .collect::<Vec<_>>()
                    .join(",");
                let values = columns.iter().map(|key| sql(&row[key.as_str()]));
                transaction.execute(
                    &format!("INSERT OR IGNORE INTO {table} ({names}) VALUES ({marks})"),
                    rusqlite::params_from_iter(values),
                )?;
            }
        }
        transaction.commit()?;
        Ok(true)
    }

    fn columns(&self, table: &str) -> Result<Vec<String>, Error> {
        let mut statement = self
            .conn
            .prepare("SELECT name FROM pragma_table_info(?1) WHERE name != 'seq'")?;
        let names = statement.query_map([table], |row| row.get(0))?;
        Ok(names.collect::<Result<_, _>>()?)
    }

    fn rows(&self, table: &str, column: &str, ids: &[String]) -> Result<Vec<Row>, Error> {
        let marks = vec!["?"; ids.len()].join(",");
        let mut statement = self.conn.prepare(&format!(
            "SELECT * FROM {table} WHERE {column} IN ({marks}) ORDER BY rowid"
        ))?;
        let names: Vec<String> = statement
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let mut rows = statement.query(rusqlite::params_from_iter(ids))?;
        let mut read = Vec::new();
        while let Some(row) = rows.next()? {
            let mut record = Row::new();
            for (index, name) in names.iter().enumerate().filter(|(_, name)| *name != "seq") {
                let value = match row.get_ref(index)? {
                    ValueRef::Integer(number) => json!(number),
                    ValueRef::Real(number) => json!(number),
                    ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
                    ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                };
                record.insert(name.clone(), value);
            }
            read.push(record);
        }
        Ok(read)
    }
}

fn sql(value: &Value) -> Sql {
    match value {
        Value::Number(number) => number.as_i64().map_or_else(
            || Sql::Real(number.as_f64().unwrap_or_default()),
            Sql::Integer,
        ),
        Value::String(text) => Sql::Text(text.clone()),
        _ => Sql::Null,
    }
}
