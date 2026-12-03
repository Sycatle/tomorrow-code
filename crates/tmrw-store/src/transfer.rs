//! A session as a file: JSON lines, the header then one line per message, each message holding
//! the bytes the journal stores. Reading one back under a new id leaves the journal as it was.

use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use crate::{Error, Journal, now_ms};

/// The version of the file format, in its header.
pub const EXPORT_VERSION: u64 = 1;

/// A session read from, or to be written into, a journal.
pub struct SessionFile {
    pub id: String,
    pub cwd: String,
    /// The role and the stored content of each message, in order.
    pub messages: Vec<(String, String)>,
}

impl SessionFile {
    /// The JSON-lines text of the file.
    pub fn to_jsonl(&self) -> String {
        let mut text =
            json!({"tmrw_export": EXPORT_VERSION, "id": self.id, "cwd": self.cwd}).to_string();
        text.push('\n');
        for (role, content) in &self.messages {
            text.push_str(&json!({"role": role, "content": content}).to_string());
            text.push('\n');
        }
        text
    }

    /// The reading version: the text of each message, under its role.
    pub fn to_markdown(&self) -> String {
        let mut text = format!("# Session {}\n\n`{}`\n", self.id, self.cwd);
        for (role, content) in &self.messages {
            text.push_str(&format!("\n## {role}\n\n{}\n", readable(content)));
        }
        text
    }

    /// Reads a file written by [`SessionFile::to_jsonl`]; the id is the one of the content, so
    /// the same file read twice names the same session.
    pub fn from_jsonl(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        let header: Value = serde_json::from_str(lines.next().ok_or("empty file")?)
            .map_err(|error| format!("header: {error}"))?;
        match header["tmrw_export"].as_u64() {
            Some(EXPORT_VERSION) => {}
            _ => return Err("not a tmrw export of a known version".to_owned()),
        }
        let mut messages = Vec::new();
        for (index, line) in lines.enumerate() {
            let row: Value = serde_json::from_str(line)
                .map_err(|error| format!("line {}: {error}", index + 2))?;
            let (Some(role), Some(content)) = (row["role"].as_str(), row["content"].as_str())
            else {
                return Err(format!("line {}: no role or content", index + 2));
            };
            messages.push((role.to_owned(), content.to_owned()));
        }
        let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        Ok(Self {
            id: format!("imp-{hash:016x}"),
            cwd: header["cwd"].as_str().unwrap_or_default().to_owned(),
            messages,
        })
    }
}

fn readable(content: &str) -> String {
    match serde_json::from_str::<Value>(content) {
        Ok(Value::String(text)) => text,
        Ok(Value::Array(blocks)) => blocks
            .iter()
            .map(|block| match block["type"].as_str() {
                Some("text") => block["text"].as_str().unwrap_or_default().to_owned(),
                Some("tool_use") => format!(
                    "`{}` {}",
                    block["name"].as_str().unwrap_or("tool"),
                    block["input"]
                ),
                Some("tool_result") => format!("```\n{}\n```", block["content"]),
                _ => String::new(),
            })
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => content.to_owned(),
    }
}

impl Journal {
    /// The session `id` as a file, or `None` when the journal does not know it.
    pub fn export_session(&self, id: &str) -> Result<Option<SessionFile>, Error> {
        let Some(cwd) = self
            .conn
            .query_row("SELECT cwd FROM sessions WHERE id = ?1", [id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?
        else {
            return Ok(None);
        };
        let messages = self
            .messages(id)?
            .into_iter()
            .map(|message| (crate::role_name(message.role).to_owned(), message.json))
            .collect();
        Ok(Some(SessionFile {
            id: id.to_owned(),
            cwd,
            messages,
        }))
    }

    /// Writes the file as a new session; false when a session of that id is already there.
    pub fn import_session(&self, file: &SessionFile) -> Result<bool, Error> {
        if self.has_session(&file.id)? {
            return Ok(false);
        }
        let transaction = self.conn.unchecked_transaction()?;
        let now = now_ms();
        transaction.execute(
            "INSERT INTO sessions (id, cwd, created_at) VALUES (?1, ?2, ?3)",
            params![file.id, file.cwd, now],
        )?;
        for (role, content) in &file.messages {
            transaction.execute(
                "INSERT INTO messages (session_id, role, content, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![file.id, role, content, now],
            )?;
        }
        transaction.commit()?;
        Ok(true)
    }
}
