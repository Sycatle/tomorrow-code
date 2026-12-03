//! What `/insights` reads: one row per session that moved in a period, with what it cost, how
//! its cache did and how many decisions the Router took. Paged by the caller, never all at once.

use rusqlite::params;

use crate::{Error, Journal};

/// A session of a period, as the report counts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInsight {
    pub id: String,
    pub cwd: String,
    /// The name the person gave it, else the title of the small model.
    pub title: Option<String>,
    /// The last message, in milliseconds since the epoch.
    pub last_message_ms: i64,
    /// The prompts the person sent.
    pub prompts: u64,
    pub cost_micro_usd: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_written_tokens: u64,
    /// The decisions of the Router in the session.
    pub route_decisions: u64,
    /// The decisions of the Router that carry a signal of the classifier (Jev, or the small model).
    pub signals: u64,
    /// What those signals cost, in micro-dollars.
    pub signals_cost_micro_usd: u64,
    /// What the small model made of the session in a few words (`bug fix`, `feature`…).
    pub facet: Option<String>,
}

impl Journal {
    /// The sessions (subagents left out) whose last message is at or after `since_ms`, most
    /// recent first, `limit` of them from `offset`.
    pub fn insights(
        &self,
        since_ms: i64,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<SessionInsight>, Error> {
        let mut statement = self.conn.prepare(
            "SELECT s.id, s.cwd,
                    COALESCE((SELECT t.title FROM session_titles t WHERE t.session_id = s.id
                              AND t.kind = 'custom' ORDER BY t.seq DESC LIMIT 1),
                             (SELECT t.title FROM session_titles t WHERE t.session_id = s.id
                              AND t.kind = 'ai' ORDER BY t.seq DESC LIMIT 1)),
                    (SELECT MAX(m.created_at) FROM messages m WHERE m.session_id = s.id) AS last,
                    (SELECT COUNT(*) FROM messages m WHERE m.session_id = s.id
                     AND m.role = 'user'),
                    COALESCE((SELECT SUM(u.cost_micro_usd) FROM turn_usage u
                              WHERE u.session_id = s.id), 0),
                    COALESCE((SELECT SUM(u.input_tokens) FROM turn_usage u
                              WHERE u.session_id = s.id), 0),
                    COALESCE((SELECT SUM(u.output_tokens) FROM turn_usage u
                              WHERE u.session_id = s.id), 0),
                    COALESCE((SELECT SUM(u.cache_read_tokens) FROM turn_usage u
                              WHERE u.session_id = s.id), 0),
                    COALESCE((SELECT SUM(u.cache_written_tokens) FROM turn_usage u
                              WHERE u.session_id = s.id), 0),
                    (SELECT COUNT(*) FROM route_decisions r WHERE r.session_id = s.id),
                    (SELECT COUNT(*) FROM route_decisions r WHERE r.session_id = s.id
                              AND json_extract(r.decision, '$.calculation.signals') IS NOT NULL),
                    CAST(COALESCE((SELECT SUM(json_extract(r.decision, '$.calculation.signals.cost_usd'))
                              FROM route_decisions r WHERE r.session_id = s.id), 0) * 1000000 AS INTEGER)
             FROM sessions s WHERE s.parent_id IS NULL AND last >= ?1
             ORDER BY last DESC LIMIT ?2 OFFSET ?3",
        )?;
        let count = |row: &rusqlite::Row<'_>, at| -> rusqlite::Result<u64> {
            Ok(u64::try_from(row.get::<_, i64>(at)?).unwrap_or(0))
        };
        let rows = statement.query_map(params![since_ms, limit as i64, offset as i64], |row| {
            Ok(SessionInsight {
                id: row.get(0)?,
                cwd: row.get(1)?,
                title: row.get(2)?,
                last_message_ms: row.get(3)?,
                prompts: count(row, 4)?,
                cost_micro_usd: count(row, 5)?,
                input_tokens: count(row, 6)?,
                output_tokens: count(row, 7)?,
                cache_read_tokens: count(row, 8)?,
                cache_written_tokens: count(row, 9)?,
                route_decisions: count(row, 10)?,
                signals: count(row, 11)?,
                signals_cost_micro_usd: count(row, 12)?,
                facet: None,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

/// A session needs more than one prompt to say anything about how the work went.
const QUALIFYING_PROMPTS: u64 = 2;

/// The report of `sessions` as a page of HTML, or `None` when none qualifies. Cost, cache rate
/// and the decisions of the Router come from the journal as they are.
pub fn render_html(sessions: &[SessionInsight], days: u32) -> Option<String> {
    let kept: Vec<&SessionInsight> = sessions
        .iter()
        .filter(|session| session.prompts >= QUALIFYING_PROMPTS)
        .collect();
    if kept.is_empty() {
        return None;
    }
    let cost: u64 = kept.iter().map(|session| session.cost_micro_usd).sum();
    let read: u64 = kept.iter().map(|session| session.cache_read_tokens).sum();
    let written: u64 = kept
        .iter()
        .map(|session| session.cache_written_tokens)
        .sum();
    let input: u64 = kept.iter().map(|session| session.input_tokens).sum();
    let routed: u64 = kept.iter().map(|session| session.route_decisions).sum();
    let seen = read + written + input;
    let rate = if seen == 0 {
        0.0
    } else {
        read as f64 * 100.0 / seen as f64
    };
    let mut page = format!(
        "<!doctype html><meta charset=utf-8><title>tmrw insights</title>\
         <style>body{{font:15px/1.5 system-ui;max-width:56rem;margin:2rem auto;padding:0 1rem}}\
         table{{border-collapse:collapse;width:100%}}td,th{{padding:.3rem .6rem;\
         border-bottom:1px solid #8884;text-align:left}}</style>\
         <h1>Last {days} days</h1>\
         <p>{} sessions · ${:.2} · cache hit rate {rate:.0}% · {routed} Router decisions</p>\
         <table><tr><th>Session<th>Prompts<th>Cost<th>Cache<th>Router<th>Kind</tr>",
        kept.len(),
        cost as f64 / 1_000_000.0,
    );
    for session in kept {
        let name = session.title.as_deref().unwrap_or(&session.id);
        let total = session.cache_read_tokens + session.cache_written_tokens + session.input_tokens;
        let hit = if total == 0 {
            0.0
        } else {
            session.cache_read_tokens as f64 * 100.0 / total as f64
        };
        page.push_str(&format!(
            "<tr><td>{}<br><small>{}</small><td>{}<td>${:.2}<td>{hit:.0}%<td>{}<td>{}</tr>",
            escape(name),
            escape(&session.cwd),
            session.prompts,
            session.cost_micro_usd as f64 / 1_000_000.0,
            session.route_decisions,
            escape(session.facet.as_deref().unwrap_or("")),
        ));
    }
    page.push_str("</table>");
    Some(page)
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
