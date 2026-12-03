//! The cockpit of `/cockpit`: what waits for a decision, what runs and what was delivered, what
//! it cost, how far each objective went, and the digest of the daemon since the last visit.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use tmrw_store::Journal;
use tmrw_work::TicketState;

/// The most rows one journal read asks for.
const PAGE: usize = 1000;

/// The tickets the journal knows, by their last state.
pub(super) struct Cockpit {
    /// `(source, reference)` to `(state, objective)`.
    tickets: BTreeMap<(String, String), (String, Option<String>)>,
}

impl Cockpit {
    pub(super) fn read(journal: &Journal) -> Result<Self, String> {
        let mut tickets = BTreeMap::new();
        let mut after = 0;
        loop {
            let page = journal
                .ticket_transitions(0, after, PAGE)
                .map_err(|error| format!("cannot read the journal: {error}"))?;
            let Some(end) = page.last().map(|row| row.seq) else {
                break;
            };
            after = end;
            for row in page {
                let ticket = row.ticket;
                tickets.insert(
                    (ticket.source, ticket.reference),
                    (ticket.state, ticket.objective),
                );
            }
        }
        Ok(Self { tickets })
    }

    fn count(&self, state: TicketState) -> usize {
        self.tickets
            .values()
            .filter(|(name, _)| name == state.as_str())
            .count()
    }

    fn sessions(&self, journal: &Journal) -> Vec<String> {
        self.tickets
            .keys()
            .filter_map(|(source, reference)| journal.ticket_sessions(source, reference, PAGE).ok())
            .flatten()
            .collect()
    }

    /// The page: `digest` is what `work.visit` returned, when the daemon answered.
    pub(super) fn render(&self, journal: &Journal, digest: Option<&serde_json::Value>) -> String {
        let sessions = self.sessions(journal);
        let cost = journal.sessions_cost(&sessions).unwrap_or_default();
        let mut text = format!(
            "To decide {} · In progress {} · Delivered {} · ${:.2} · cache hit {}",
            self.count(TicketState::Waiting),
            self.count(TicketState::Working),
            self.count(TicketState::Delivered),
            cost.cost_micro_usd as f64 / 1_000_000.0,
            cost.cache_hit_rate()
                .map_or("n/a".to_owned(), |rate| format!("{:.0}%", rate * 100.0)),
        );
        let mut objectives: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for (state, objective) in self.tickets.values() {
            if let Some(objective) = objective {
                let entry = objectives.entry(objective).or_default();
                entry.1 += 1;
                entry.0 += usize::from(state == TicketState::Delivered.as_str());
            }
        }
        for (objective, (done, total)) in objectives {
            let _ = write!(text, "\n  {objective}: {done}/{total} delivered");
        }
        // The share of the input cost each plugin's tokens account for, at the average price.
        let plugins = journal.plugin_tokens(&sessions).unwrap_or_default();
        for (plugin, tokens) in plugins.iter().filter(|_| cost.cache_input_tokens > 0) {
            let share = *tokens as f64 / cost.cache_input_tokens as f64;
            let _ = write!(
                text,
                "\n  plugin {plugin}: {tokens} tokens, ~${:.2}",
                share * cost.cost_micro_usd as f64 / 1_000_000.0,
            );
        }
        if let Some(digest) = digest.filter(|digest| digest["since"].is_i64()) {
            let number = |key: &str| digest[key].as_u64().unwrap_or(0);
            let _ = write!(
                text,
                "\nSince your last visit: {} to decide, {} in progress, {} delivered, ${:.2}",
                number("to_decide"),
                number("in_progress"),
                number("delivered"),
                number("cost_micro_usd") as f64 / 1_000_000.0,
            );
        }
        text
    }
}
