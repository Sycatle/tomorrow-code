//! `tmrw usage` and `tmrw stats`: the tokens, the cost and the routing of the sessions, read from the journal.

use std::io::Write;
use std::path::Path;

use tmrw_store::{Journal, SessionInsight};

use crate::cli::UsageArgs;

/// The sessions of the journal touched in the last `days` days.
pub struct UsageReport {
    sessions: Vec<SessionInsight>,
    days: u32,
}

impl UsageReport {
    /// Reads the journal at `journal`.
    ///
    /// # Errors
    /// The journal cannot be opened or read.
    pub fn read(journal: &Path, days: u32) -> Result<Self, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(0));
        let journal =
            Journal::open(journal).map_err(|error| format!("cannot open the journal: {error}"))?;
        let sessions = journal
            .insights(now - i64::from(days) * 86_400_000, 100_000, 0)
            .map_err(|error| format!("cannot read the journal: {error}"))?;
        Ok(Self { sessions, days })
    }

    fn sum(&self, field: fn(&SessionInsight) -> u64) -> u64 {
        self.sessions.iter().map(field).sum()
    }

    /// One line per session, then the totals; `route` adds the decisions of the Router, `jev` its signals and their cost.
    ///
    /// # Errors
    /// The output cannot be written.
    pub fn usage(&self, route: bool, jev: bool, out: &mut impl Write) -> std::io::Result<()> {
        for s in &self.sessions {
            let title = s.title.as_deref().unwrap_or("");
            write!(
                out,
                "{}\t{}\tin {}\tout {}\tcache {}\t${:.2}",
                s.id,
                title,
                s.input_tokens,
                s.output_tokens,
                s.cache_read_tokens,
                s.cost_micro_usd as f64 / 1_000_000.0
            )?;
            if route {
                write!(out, "\troute {}", s.route_decisions)?;
            }
            if jev {
                write!(
                    out,
                    "\tjev {}\t${:.4}",
                    s.signals,
                    s.signals_cost_micro_usd as f64 / 1_000_000.0
                )?;
            }
            writeln!(out)?;
        }
        self.stats(out)
    }

    /// The totals of the period.
    ///
    /// # Errors
    /// The output cannot be written.
    pub fn stats(&self, out: &mut impl Write) -> std::io::Result<()> {
        let (input, read) = (
            self.sum(|s| s.input_tokens),
            self.sum(|s| s.cache_read_tokens),
        );
        let cache = (read * 100).checked_div(input + read).unwrap_or(0);
        writeln!(
            out,
            "Last {} days: {} sessions, {} prompts, {input} in, {} out, cache {cache}%, {} routed, ${:.2}",
            self.days,
            self.sessions.len(),
            self.sum(|s| s.prompts),
            self.sum(|s| s.output_tokens),
            self.sum(|s| s.route_decisions),
            self.sum(|s| s.cost_micro_usd) as f64 / 1_000_000.0,
        )
    }
}

/// Runs `tmrw usage` (`stats_only` false) or `tmrw stats`.
///
/// # Errors
/// The journal cannot be read or the output written.
pub fn run(
    args: &UsageArgs,
    stats_only: bool,
    journal: &Path,
    out: &mut impl Write,
) -> Result<(), String> {
    let report = UsageReport::read(journal, args.days)?;
    if stats_only {
        report.stats(out)
    } else {
        report.usage(args.route, args.jev, out)
    }
    .map_err(|error| error.to_string())
}
