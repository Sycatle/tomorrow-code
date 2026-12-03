//! The conversations of a session as `.jsonl` files in the format of Claude Code's transcripts,
//! which hooks read by `transcript_path` and `agent_transcript_path`. Written from the journal,
//! the only source, the first time a hook needs one, then only appended to.

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};
use tmrw_hooks::Transcripts;
use tmrw_provider::Role;
use tmrw_store::Journal;

pub struct JournalTranscripts {
    journal: PathBuf,
    cwd: String,
    dir: PathBuf,
    /// For each conversation written: how many messages its file holds, and the last one's id.
    written: Mutex<HashMap<String, (usize, Option<String>)>>,
}

impl JournalTranscripts {
    pub fn new(journal: PathBuf, cwd: String) -> Self {
        Self {
            journal,
            cwd,
            dir: tmrw_tools::scratch_dir().join("transcripts"),
            written: Mutex::default(),
        }
    }

    fn file(&self, session: &str) -> PathBuf {
        let name = session
            .chars()
            .map(
                |c| match c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    true => c,
                    false => '_',
                },
            )
            .collect::<String>();
        self.dir.join(format!("{name}.jsonl"))
    }

    fn update(&self, session: &str) -> std::io::Result<PathBuf> {
        let path = self.file(session);
        let journal = Journal::open(&self.journal).map_err(std::io::Error::other)?;
        let messages = journal.messages(session).map_err(std::io::Error::other)?;
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        let (count, last) = written.entry(session.to_owned()).or_default();
        if *count == 0 || !path.exists() {
            std::fs::create_dir_all(&self.dir)?;
            std::fs::write(&path, "")?;
            *count = 0;
            *last = None;
        }
        let mut out = std::fs::OpenOptions::new().append(true).open(&path)?;
        for (index, message) in messages.iter().enumerate().skip(*count) {
            let role = match message.role {
                Role::Assistant => "assistant",
                Role::System => "system",
                _ => "user",
            };
            let content = serde_json::from_str::<Value>(&message.json).unwrap_or(Value::Null);
            let uuid = format!("{session}-{}", index + 1);
            let line = json!({
                "parentUuid": last,
                "isSidechain": false,
                "userType": "external",
                "cwd": self.cwd,
                "sessionId": session,
                "type": role,
                "message": {"role": role, "content": content},
                "uuid": uuid,
            });
            writeln!(out, "{line}")?;
            *last = Some(uuid);
        }
        *count = messages.len().max(*count);
        Ok(path)
    }
}

impl Transcripts for JournalTranscripts {
    fn path(&self, session: &str) -> Option<PathBuf> {
        match self.update(session) {
            Ok(path) => Some(path),
            Err(error) => {
                tracing::warn!("Hooks: the transcript of {session} could not be written: {error}");
                None
            }
        }
    }
}
