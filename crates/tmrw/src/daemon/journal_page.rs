//! The Journal page of the web: the history of the sessions by day (`GET /api/history`), and the
//! review of a period against the one before (`GET /api/bilan?period=`), read from the journal and
//! from the state of the page.

use std::collections::BTreeMap;

use tmrw_store::{Journal, ObservedTicket};
use tmrw_web_types::{
    Bilan, BilanItem, BilanPeriod, BilanProject, History, HistoryDay, HistoryItem, Session,
    SessionState, Stuck, StuckKind,
};

/// The most sessions read per project.
const PER_PROJECT: usize = 200;
/// The most transitions of tickets read for a review.
const TRANSITIONS: usize = 1000;
const DAY: i64 = 24 * 3600;

/// What the history keeps: the words searched, a state, a project.
#[derive(Default)]
pub(super) struct Filter {
    pub(super) q: String,
    pub(super) state: Option<SessionState>,
    pub(super) repo: Option<String>,
}

/// The journal of the daemon and the sessions of its page.
pub(super) struct JournalPage<'a> {
    journal: &'a Journal,
    projects: &'a [String],
    rows: &'a [Session],
}

impl<'a> JournalPage<'a> {
    pub(super) fn new(journal: &'a Journal, projects: &'a [String], rows: &'a [Session]) -> Self {
        Self {
            journal,
            projects,
            rows,
        }
    }

    /// The sessions of the projects that ended in the journal, newest first.
    fn items(&self) -> Vec<HistoryItem> {
        let mut items = Vec::new();
        for project in self.projects {
            let Ok(sessions) = self.journal.recent_sessions(project, PER_PROJECT) else {
                continue;
            };
            for summary in sessions {
                let ids = [summary.id.clone()];
                let cost = self
                    .journal
                    .sessions_cost(&ids)
                    .map_or(0, |cost| cost.cost_micro_usd / 10_000);
                let first = self
                    .journal
                    .prompt_times(&summary.id)
                    .ok()
                    .and_then(|times| times.first().copied())
                    .unwrap_or(summary.last_message_ms);
                let state = self
                    .rows
                    .iter()
                    .find(|row| row.id == summary.id)
                    .map_or(SessionState::Done, |row| row.state);
                let estimate = self.estimate_cents(&summary.id);
                items.push(HistoryItem {
                    title: summary.title(),
                    id: summary.id,
                    state,
                    result: summary.pr.map(|pr| format!("PR #{pr}")).unwrap_or_default(),
                    project: project.clone(),
                    cost_cents: cost,
                    estimate_cents: estimate,
                    secs: u32::try_from((summary.last_message_ms - first).max(0) / 1000)
                        .unwrap_or(u32::MAX),
                    at: summary.last_message_ms / 1000,
                });
            }
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.at));
        items
    }

    /// The estimate journaled before the launch of the plan of `session`, the last one, in cents.
    fn estimate_cents(&self, session: &str) -> Option<u64> {
        let decisions = self.journal.route_decisions(session).ok()?;
        let total = decisions
            .iter()
            .rev()
            .find(|(_, decision)| decision.calculation["estimate"] == true)?
            .1
            .calculation["total_usd"]
            .as_f64()?;
        Some((total * 100.0).round().max(0.0) as u64)
    }

    /// The sessions that match `filter`, by day, the newest first.
    pub(super) fn history(&self, filter: &Filter) -> History {
        let needle = filter.q.to_lowercase();
        let mut days: BTreeMap<i64, Vec<HistoryItem>> = BTreeMap::new();
        for item in self.items() {
            let kept = filter.state.is_none_or(|state| item.state == state)
                && filter
                    .repo
                    .as_ref()
                    .is_none_or(|repo| item.project == *repo)
                && (needle.is_empty()
                    || format!("{} {}", item.title, item.result)
                        .to_lowercase()
                        .contains(&needle));
            if kept {
                days.entry(midnight(item.at)).or_default().push(item);
            }
        }
        History {
            days: days
                .into_iter()
                .rev()
                .map(|(day, items)| HistoryDay { day, items })
                .collect(),
            hits: Vec::new(),
        }
    }

    /// The review of `period` up to `now`, compared with the period of the same length before it.
    pub(super) fn bilan(&self, period: BilanPeriod, now: i64) -> Bilan {
        let from = match period {
            BilanPeriod::Day => midnight(now),
            BilanPeriod::Week => now - 7 * DAY,
            BilanPeriod::Month => now - 30 * DAY,
        };
        let before = from - (now - from);
        let delivered = self.delivered(before);
        let shipped_in = |start: i64, end: i64| {
            delivered
                .iter()
                .filter(|row| (start * 1000..end * 1000).contains(&row.observed_at))
                .count() as u32
        };
        let items = self.items();
        let agent_secs = |start: i64, end: i64| {
            items
                .iter()
                .filter(|item| (start..end).contains(&item.at))
                .map(|item| u64::from(item.secs))
                .sum()
        };
        let failed: Vec<&Session> = self
            .rows
            .iter()
            .filter(|row| row.state == SessionState::Failed)
            .filter(|row| row.ended_at.unwrap_or(row.started_at) >= from)
            .collect();
        let projects = self
            .projects
            .iter()
            .map(|project| BilanProject {
                project: project.clone(),
                ok: delivered
                    .iter()
                    .filter(|row| row.observed_at >= from * 1000)
                    .filter(|row| row.ticket.source.contains(project.as_str()))
                    .count() as u32,
                bad: failed.iter().filter(|row| row.project == *project).count() as u32,
                open: self
                    .rows
                    .iter()
                    .filter(|row| row.project == *project)
                    .filter(|row| {
                        matches!(row.state, SessionState::Working | SessionState::Waiting)
                    })
                    .count() as u32,
                note: String::new(),
            })
            .collect();
        let stuck = failed
            .iter()
            .map(|row| Stuck {
                kind: StuckKind::Failed,
                title: row.title.clone(),
                detail: row.status.clone(),
            })
            .chain(
                self.rows
                    .iter()
                    .filter(|row| row.state == SessionState::Waiting)
                    .map(|row| Stuck {
                        kind: StuckKind::Waiting,
                        title: row.title.clone(),
                        detail: row.status.clone(),
                    }),
            )
            .collect();
        Bilan {
            period,
            from,
            to: now,
            shipped: shipped_in(from, now + 1),
            shipped_prev: shipped_in(before, from),
            agent_secs: agent_secs(from, now + 1),
            agent_secs_prev: agent_secs(before, from),
            human_secs: 0,
            human_secs_prev: 0,
            capacity_pct: 0,
            capacity_pct_prev: 0,
            fixed: 0,
            failures: failed.len() as u32,
            projects,
            delivered: delivered
                .iter()
                .filter(|row| row.observed_at >= from * 1000)
                .rev()
                .map(|row| BilanItem {
                    title: row.ticket.title.clone(),
                    detail: row.ticket.reference.clone(),
                    at: row.observed_at / 1000,
                })
                .collect(),
            stuck,
            drift: None,
        }
    }

    /// The tickets that became delivered since `since` (seconds), oldest first.
    fn delivered(&self, since: i64) -> Vec<ObservedTicket> {
        let mut found = Vec::new();
        let mut after = 0;
        while let Ok(page) = self
            .journal
            .ticket_transitions(since * 1000, after, TRANSITIONS)
        {
            let Some(end) = page.last().map(|row| row.seq) else {
                break;
            };
            after = end;
            found.extend(page.into_iter().filter(|row| {
                row.ticket.state == "delivered"
                    && row.previous_state.as_deref() != Some("delivered")
            }));
            if found.len() >= TRANSITIONS {
                break;
            }
        }
        found
    }
}

/// The local midnight of the day of `at` (seconds).
fn midnight(at: i64) -> i64 {
    jiff::Timestamp::from_second(at)
        .ok()
        .and_then(|stamp| {
            stamp
                .to_zoned_datetime(jiff::tz::TimeZone::system())
                .start_of_day()
                .ok()
        })
        .map_or(at - at.rem_euclid(DAY), |day| day.timestamp().as_second())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_history_lists_a_project_session_and_the_review_counts_its_failure() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.db")).unwrap();
        journal.open_session("s1", "/p").unwrap();
        journal
            .append(
                "s1",
                &tmrw_provider::SharedMessage::new(&tmrw_provider::Message {
                    role: tmrw_provider::Role::User,
                    content: vec![tmrw_provider::ContentBlock::text("Répare le banc")],
                }),
            )
            .unwrap();
        let projects = ["/p".to_owned()];
        let mut failed = Session {
            id: "s2".to_owned(),
            title: "Banc".to_owned(),
            project: "/p".to_owned(),
            branch: "main".to_owned(),
            state: SessionState::Failed,
            status: "2 tests rouges".to_owned(),
            account: String::new(),
            started_at: 0,
            ended_at: None,
            objective: None,
            ticket: None,
            segments: Vec::new(),
            host: None,
            progress: None,
        };
        let now = jiff::Timestamp::now().as_second();
        failed.ended_at = Some(now - 60);
        let rows = [failed];
        let page = JournalPage::new(&journal, &projects, &rows);

        let history = page.history(&Filter::default());
        assert_eq!(history.days.len(), 1);
        assert_eq!(history.days[0].items[0].title, "Répare le banc");
        assert_eq!(history.days[0].items[0].state, SessionState::Done);
        let none = page.history(&Filter {
            q: "absent".to_owned(),
            ..Filter::default()
        });
        assert!(none.days.is_empty());

        let bilan = page.bilan(BilanPeriod::Week, now);
        assert_eq!(bilan.failures, 1);
        assert_eq!(bilan.projects[0].bad, 1);
        assert_eq!(bilan.stuck[0].kind, StuckKind::Failed);
    }
}
