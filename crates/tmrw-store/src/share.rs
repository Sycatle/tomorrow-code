//! `share_links`: the read-only links of `/share`, one token per link, limited to one session,
//! expiring, revocable (decision « share-audience » of the P6-3 framing).

use rusqlite::{OptionalExtension, params};

use crate::{Error, Journal, now_ms};

/// How long a link opens, in milliseconds: 30 days.
pub const SHARE_TTL_MS: i64 = 30 * 86_400_000;

/// Created with the rest of the schema.
pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS share_links (
    token TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS share_links_by_session ON share_links(session_id);
";

impl Journal {
    /// A new link token for the session, valid for [`SHARE_TTL_MS`]; `None` for an unknown session.
    pub fn create_share(&self, session_id: &str) -> Result<Option<String>, Error> {
        if !self.has_session(session_id)? {
            return Ok(None);
        }
        let mut bytes = [0u8; 24];
        getrandom::fill(&mut bytes).expect("the system provides randomness");
        let token: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO share_links (token, session_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
            params![token, session_id, now, now + SHARE_TTL_MS],
        )?;
        Ok(Some(token))
    }

    /// The session a token opens, `None` when the token is unknown, revoked or expired.
    pub fn shared_session(&self, token: &str) -> Result<Option<String>, Error> {
        Ok(self
            .conn
            .query_row(
                "SELECT session_id FROM share_links WHERE token = ?1 AND expires_at > ?2",
                params![token, now_ms()],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Revokes every link of the session; the tokens they had.
    pub fn revoke_shares(&self, session_id: &str) -> Result<Vec<String>, Error> {
        let mut statement = self
            .conn
            .prepare("DELETE FROM share_links WHERE session_id = ?1 RETURNING token")?;
        let tokens = statement
            .query_map([session_id], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(tokens)
    }

    /// The page a link opens: the session as read-only text, `None` when the token opens nothing.
    pub fn shared_page(&self, token: &str) -> Result<Option<String>, Error> {
        let Some(id) = self.shared_session(token)? else {
            return Ok(None);
        };
        Ok(self.export_session(&id)?.map(|file| {
            let text = file
                .to_markdown()
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!(
                "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\"><meta name=robots content=noindex><title>Session</title>\
<body style=\"font:15px/1.5 ui-monospace,monospace;max-width:80ch;margin:2rem auto;padding:0 1rem\"><pre style=\"white-space:pre-wrap\">{text}</pre></body>"
            )
        }))
    }
}
