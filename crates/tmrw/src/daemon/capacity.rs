//! The Capacity page of the web (`GET /api/capacity`): what each project took of the spending
//! over 30 days, the load and the cache hit rate day by day, and the sessions that cost most this
//! week, read from the journal. The quotas of the accounts are not read here.

use tmrw_store::Journal;
use tmrw_web_types::{CapacityReport, DayLoad, ProjectShare, Share, TopSession};

const DAY: i64 = 24 * 3600;
/// The days of the charts.
const DAYS: i64 = 30;
/// The sessions of the top, and how many of each project are read to find them.
const TOP: usize = 5;
const READ: usize = 100;

/// The report up to `now`, `midnight` being the start of today (seconds).
pub(super) fn report(
    journal: &Journal,
    projects: &[String],
    now: i64,
    midnight: i64,
) -> CapacityReport {
    let starts: Vec<i64> = (0..=DAYS)
        .map(|back| midnight - (DAYS - 1 - back) * DAY)
        .collect();
    let spent = |project: &str, since: i64| {
        journal
            .activity_since(project, since * 1000)
            .map_or(0, |(_, cost)| cost)
    };
    // What each project spent since the start of each day, then day by day.
    let since: Vec<Vec<u64>> = projects
        .iter()
        .map(|project| starts.iter().map(|start| spent(project, *start)).collect())
        .collect();
    let total: u64 = since.iter().map(|days| days[0]).sum();
    let share_projects = projects
        .iter()
        .zip(&since)
        .map(|(project, days)| ProjectShare {
            project: project.clone(),
            pct: percent(days[0], total),
            note: String::new(),
        })
        .collect();
    let days = (0..DAYS as usize)
        .map(|day| {
            let load: Vec<u64> = since
                .iter()
                .map(|days| days[day].saturating_sub(days[day + 1]))
                .collect();
            let sum: u64 = load.iter().sum();
            let window = |start: i64| journal.cost_since(start * 1000).unwrap_or_default();
            let (from, to) = (window(starts[day]), window(starts[day + 1]));
            let read = from.cache_read_tokens.saturating_sub(to.cache_read_tokens);
            let input = from
                .cache_input_tokens
                .saturating_sub(to.cache_input_tokens);
            DayLoad {
                day: starts[day],
                shares: load.iter().map(|cost| percent(*cost, sum)).collect(),
                hit_tenths: if input == 0 {
                    0
                } else {
                    u32::try_from(read * 1000 / input).unwrap_or(1000)
                },
            }
        })
        .collect();
    CapacityReport {
        alert: None,
        week_pct: 0,
        forecast_pct: 0,
        full_account: None,
        full_at: None,
        accounts: Vec::new(),
        projects: share_projects,
        days,
        top: top(journal, projects, now - 7 * DAY),
    }
}

/// The sessions of the week that cost most.
fn top(journal: &Journal, projects: &[String], since: i64) -> Vec<TopSession> {
    let mut found: Vec<(u64, TopSession)> = projects
        .iter()
        .filter_map(|project| journal.recent_sessions(project, READ).ok())
        .flatten()
        .filter(|summary| summary.last_message_ms >= since * 1000)
        .filter_map(|summary| {
            let cost = journal
                .sessions_cost(std::slice::from_ref(&summary.id))
                .ok()?;
            let first = journal
                .prompt_times(&summary.id)
                .ok()
                .and_then(|times| times.first().copied())
                .unwrap_or(summary.last_message_ms);
            let account = journal
                .session_account(&summary.id)
                .ok()
                .flatten()
                .unwrap_or_default();
            Some((
                cost.cost_micro_usd,
                TopSession {
                    title: summary.title(),
                    account,
                    share: Share::Dollars {
                        cents: cost.cost_micro_usd / 10_000,
                    },
                    secs: u32::try_from((summary.last_message_ms - first).max(0) / 1000)
                        .unwrap_or(u32::MAX),
                    cache_pct: cost
                        .cache_hit_rate()
                        .map_or(0, |rate| (rate * 100.0).round() as u32),
                    session: Some(summary.id),
                },
            ))
        })
        .collect();
    found.sort_by_key(|(cost, _)| std::cmp::Reverse(*cost));
    found
        .into_iter()
        .take(TOP)
        .map(|(_, session)| session)
        .collect()
}

fn percent(part: u64, whole: u64) -> u32 {
    if whole == 0 {
        0
    } else {
        u32::try_from(part * 100 / whole).unwrap_or(100)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_journal_gives_thirty_empty_days_and_no_top() {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.db")).unwrap();
        journal.open_session("s1", "/p").unwrap();
        let now = 100 * DAY + 3600;
        let report = report(&journal, &["/p".to_owned()], now, 100 * DAY);
        assert_eq!(report.days.len(), 30);
        assert_eq!(report.days[29].day, 100 * DAY);
        assert_eq!(report.days[0].day, 71 * DAY);
        assert!(report.days.iter().all(|day| day.shares == [0]));
        assert_eq!(report.projects[0].pct, 0);
        assert!(report.top.is_empty());
    }
}
