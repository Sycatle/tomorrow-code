//! `tmrw audit`: the security decisions the journal keeps (#74), by session, kind and period.

use std::io::Write;
use std::path::Path;

use clap::Args;
use clap::builder::PossibleValuesParser;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use serde_json::{Value, json};
use tmrw_core::SecurityEvent;
use tmrw_store::{AuditQuery, Audited, Journal};

#[derive(Debug, Args)]
pub struct AuditArgs {
    /// Only the decisions of this session: its id, or the start of it
    #[arg(long)]
    pub session: Option<String>,
    /// Only the decisions of this kind
    #[arg(long, value_parser = PossibleValuesParser::new(SecurityEvent::KINDS))]
    pub kind: Option<String>,
    /// From this time on: a date (2026-12-01), an RFC 3339 time, or a time back from now (30m,
    /// 2h, 7d, 2w)
    #[arg(long, value_parser = parse_time, value_name = "TIME")]
    pub since: Option<i64>,
    /// Before this time, written as for --since
    #[arg(long, value_parser = parse_time, value_name = "TIME")]
    pub until: Option<i64>,
    /// One JSON object per line
    #[arg(long)]
    pub json: bool,
}

impl AuditArgs {
    fn query(&self) -> AuditQuery {
        let mut query = AuditQuery::default().between(self.since, self.until);
        if let Some(session) = &self.session {
            query = query.session(session);
        }
        if let Some(kind) = &self.kind {
            query = query.kind(kind);
        }
        query
    }

    /// Lists what the journal at `journal` holds: 0, or 1 when it cannot be read.
    pub fn run(&self, journal: &Path, out: &mut impl Write, err: &mut impl Write) -> i32 {
        let found = match Journal::open(journal).and_then(|journal| journal.audit(&self.query())) {
            Ok(found) => found,
            Err(error) => {
                let _ = writeln!(err, "Error: cannot read the journal: {error}");
                return 1;
            }
        };
        if found.is_empty() && !self.json {
            let _ = writeln!(out, "No security decisions.");
            return 0;
        }
        for entry in &found {
            let line = match self.json {
                true => json_line(entry).to_string(),
                false => text_line(entry),
            };
            if writeln!(out, "{line}").is_err() {
                return 1;
            }
        }
        0
    }
}

/// `--since` and `--until`: Unix milliseconds.
fn parse_time(text: &str) -> Result<i64, String> {
    let text = text.trim();
    let unit = |suffix: char| match suffix {
        's' => Some(1_000),
        'm' => Some(60_000),
        'h' => Some(3_600_000),
        'd' => Some(86_400_000),
        'w' => Some(7 * 86_400_000),
        _ => None,
    };
    if let Some(suffix) = text.chars().last()
        && let Some(unit) = unit(suffix)
        && let Ok(count) = text[..text.len() - 1].parse::<i64>()
    {
        return Ok(Timestamp::now().as_millisecond() - count.saturating_mul(unit));
    }
    if let Ok(at) = text.parse::<Timestamp>() {
        return Ok(at.as_millisecond());
    }
    text.parse::<Date>()
        .ok()
        .and_then(|date| date.to_zoned_datetime(TimeZone::system()).ok())
        .map(|zoned| zoned.timestamp().as_millisecond())
        .ok_or_else(|| format!("`{text}` is no date, RFC 3339 time nor duration (30m, 2h, 7d)"))
}

fn local(at_ms: i64) -> String {
    Timestamp::from_millisecond(at_ms)
        .map(|at| {
            at.to_zoned_datetime(TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_default()
}

fn text_line(entry: &Audited) -> String {
    let (tool, _) = entry.event.call();
    let session: String = entry.session_id.chars().take(8).collect();
    format!(
        "{}  {session}  {tool}  {}",
        local(entry.at_ms),
        entry.event.summary()
    )
}

fn json_line(entry: &Audited) -> Value {
    let mut line = json!({
        "session_id": entry.session_id,
        "at": Timestamp::from_millisecond(entry.at_ms).map(|at| at.to_string()).unwrap_or_default(),
    });
    if let (Some(line), Ok(Value::Object(event))) =
        (line.as_object_mut(), serde_json::to_value(&entry.event))
    {
        line.extend(event);
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_a_date_an_rfc_3339_time_or_a_time_back_from_now() {
        let now = Timestamp::now().as_millisecond();
        let back = parse_time("2h").unwrap();
        assert!((now - back - 7_200_000).abs() < 5_000);
        assert_eq!(
            parse_time("2026-12-01T00:00:00Z").unwrap(),
            1_796_083_200_000
        );
        assert!(parse_time("2026-12-01").is_ok());
        assert!(parse_time("yesterday").is_err());
    }
}
