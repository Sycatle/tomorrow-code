//! The objectives of the web: the headings of the backlog files and the milestones the tickets sit
//! under, each with its progress, its pace over 14 days and the date that pace reaches the end.

use std::collections::BTreeMap;

use tmrw_store::Journal;
use tmrw_web_types::{
    Autopilot, Envelope, Health, Lever, Objective, ObjectiveDetail, SessionState, Source, Ticket,
};

const DAY: i64 = 24 * 3600;
/// How late the forecast may run past the target before the objective is at risk (spec 2-web,
/// § 5.2).
const SLACK: i64 = 2 * DAY;
/// The days of the pace.
const PACE: usize = 14;
/// The most transitions read for the pace.
const TRANSITIONS: usize = 1000;

/// The id of the objective `name` of `project`, which its tickets carry.
pub(super) fn id(project: &str, name: &str) -> String {
    format!("{project}#{name}")
}

/// The objectives of `tickets`, by project then name; the pace is read from `journal`.
pub(super) fn list(tickets: &[Ticket], journal: Option<&Journal>, now: i64) -> Vec<Objective> {
    let delivered = journal
        .map(|journal| delivered(journal, now))
        .unwrap_or_default();
    let mut grouped: BTreeMap<&str, Vec<&Ticket>> = BTreeMap::new();
    for ticket in tickets {
        if let Some(objective) = ticket.objective.as_deref() {
            grouped.entry(objective).or_default().push(ticket);
        }
    }
    grouped
        .into_iter()
        .map(|(id, tickets)| objective(id, &tickets, &delivered, now))
        .collect()
}

/// The page of the objective `id`.
pub(super) fn detail(
    id: &str,
    tickets: Vec<Ticket>,
    journal: Option<&Journal>,
    now: i64,
) -> Option<ObjectiveDetail> {
    let objective = list(&tickets, journal, now)
        .into_iter()
        .find(|objective| objective.id == id)?;
    Some(ObjectiveDetail {
        objective,
        levers: Vec::new(),
        tickets: tickets
            .into_iter()
            .filter(|ticket| ticket.objective.as_deref() == Some(id))
            .collect(),
        more_done: 0,
        feed: Vec::new(),
    })
}

fn objective(id: &str, tickets: &[&Ticket], delivered: &[(String, i64)], now: i64) -> Objective {
    let count = |state: SessionState| {
        u32::try_from(
            tickets
                .iter()
                .filter(|ticket| ticket.state == state)
                .count(),
        )
        .unwrap_or(u32::MAX)
    };
    let done = count(SessionState::Done);
    let total = u32::try_from(tickets.len()).unwrap_or(u32::MAX);
    let agents = count(SessionState::Working);
    let waiting = count(SessionState::Waiting);
    let start = now - now.rem_euclid(DAY) - (PACE as i64 - 1) * DAY;
    let mut pace = vec![0u32; PACE];
    for (ticket, at) in delivered {
        if tickets.iter().any(|mine| mine.id == *ticket)
            && *at >= start
            && let Some(day) = pace.get_mut(usize::try_from((at - start) / DAY).unwrap_or(PACE))
        {
            *day += 1;
        }
    }
    let per_day = f64::from(pace.iter().sum::<u32>()) / PACE as f64;
    let left = total - done;
    let forecast =
        (left > 0 && per_day > 0.0).then(|| now + (f64::from(left) / per_day * DAY as f64) as i64);
    let blocked = left > 0 && agents == 0 && waiting > 0;
    let (project, name) = id.split_once('#').unwrap_or(("", id));
    Objective {
        id: id.to_owned(),
        project: project.to_owned(),
        name: name.to_owned(),
        done,
        total,
        health: if blocked {
            Health::Blocked
        } else {
            Health::OnTrack
        },
        due: 0,
        forecast,
        autopilot: Autopilot::Manual,
        agents,
        reason: blocked.then(|| format!("{waiting} ticket(s) wait for a decision")),
        source: if tickets
            .iter()
            .any(|ticket| ticket.id.starts_with("github:"))
        {
            Source::Milestone
        } else {
            Source::BacklogFile
        },
        started_at: 0,
        pace,
        lever: None,
        envelope: Envelope {
            max_agents: 1,
            accounts: String::new(),
            autonomy: super::web::autonomy(std::path::Path::new(project)),
            always_mine: Vec::new(),
            modified: Vec::new(),
            learned: None,
        },
    }
}

/// What applying a lever does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Remedy {
    /// The pilot takes each next ticket day and night.
    Autopilot,
    /// The target moves to this date (seconds).
    Target(i64),
}

/// `objective` with the target the person set, `target`, and its health against it.
/// `piloted` when the pilot of the daemon follows it (its project is the daemon's folder).
pub(super) fn aimed(mut objective: Objective, target: Option<i64>, piloted: bool) -> Objective {
    if let Some(due) = target {
        objective.due = due;
        if objective.health == Health::OnTrack
            && objective.forecast.is_some_and(|end| end > due + SLACK)
        {
            objective.health = Health::AtRisk;
            objective.reason = Some("the forecast end is past the target".into());
        }
    }
    objective.lever = levers(&objective, piloted)
        .into_iter()
        .next()
        .map(|(lever, _)| lever.label);
    objective
}

/// The levers of an objective at risk, the least expensive first; the pilot's only when it
/// follows the objective (`piloted`).
pub(super) fn levers(objective: &Objective, piloted: bool) -> Vec<(Lever, Remedy)> {
    let (Health::AtRisk, Some(end)) = (objective.health, objective.forecast) else {
        return Vec::new();
    };
    let date = |at: i64| {
        jiff::Timestamp::from_second(at)
            .map(|at| at.strftime("%Y-%m-%d").to_string())
            .unwrap_or_default()
    };
    let mut levers = Vec::new();
    if piloted && objective.autopilot != Autopilot::Auto {
        levers.push((
            Lever {
                label: "Autopilot day and night".into(),
                note: "the next ticket starts as soon as the previous one is delivered".into(),
                result: format!("done by {}", date(end)),
            },
            Remedy::Autopilot,
        ));
    }
    levers.push((
        Lever {
            label: "Push back the target".into(),
            note: format!("from {} to the forecast end", date(objective.due)),
            result: format!("target {}", date(end)),
        },
        Remedy::Target(end),
    ));
    levers
}

/// The tickets delivered over the days of the pace: their id and when (seconds).
fn delivered(journal: &Journal, now: i64) -> Vec<(String, i64)> {
    let since = (now - PACE as i64 * DAY) * 1000;
    let mut found = Vec::new();
    let mut after = 0;
    while let Ok(page) = journal.ticket_transitions(since, after, TRANSITIONS) {
        let Some(end) = page.last().map(|row| row.seq) else {
            break;
        };
        after = end;
        found.extend(
            page.into_iter()
                .filter(|row| {
                    row.ticket.state == "delivered"
                        && row.previous_state.as_deref() != Some("delivered")
                })
                .map(|row| {
                    (
                        format!("{} {}", row.ticket.source, row.ticket.reference),
                        row.observed_at / 1000,
                    )
                }),
        );
        if found.len() >= TRANSITIONS {
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(id: &str, objective: &str, state: SessionState) -> Ticket {
        Ticket {
            id: id.to_owned(),
            title: id.to_owned(),
            objective: Some(objective.to_owned()),
            project: "/p".to_owned(),
            state,
            session: None,
            source: String::new(),
            repos: Vec::new(),
            group_repos: Vec::new(),
            prs: Vec::new(),
            mine: false,
            assignee: None,
            labels: Vec::new(),
        }
    }

    #[test]
    fn an_objective_counts_its_tickets_and_projects_its_end_from_its_pace() {
        let goal = id("/p", "Router");
        let tickets = [
            ticket("backlog:/p/b.md a", &goal, SessionState::Done),
            ticket("backlog:/p/b.md b", &goal, SessionState::Waiting),
            ticket(
                "backlog:/p/b.md c",
                &id("/p", "Autre"),
                SessionState::Queued,
            ),
        ];
        let now = 100 * DAY + 3600;
        let delivered = [("backlog:/p/b.md a".to_owned(), now - 60)];
        let refs: Vec<&Ticket> = tickets[..2].iter().collect();
        let found = objective(&goal, &refs, &delivered, now);
        assert_eq!(
            (found.project.as_str(), found.name.as_str()),
            ("/p", "Router")
        );
        assert_eq!((found.done, found.total, found.agents), (1, 2, 0));
        assert_eq!(found.health, Health::Blocked);
        assert_eq!(found.pace[PACE - 1], 1);
        assert_eq!(found.forecast, Some(now + 14 * DAY));
        assert_eq!(list(&tickets, None, now).len(), 2);
        let page = detail(&goal, tickets.to_vec(), None, now).unwrap();
        assert_eq!(page.tickets.len(), 2);
    }

    #[test]
    fn an_objective_past_its_target_is_at_risk_with_its_levers() {
        let goal = id("/p", "Router");
        let tickets = [ticket("a", &goal, SessionState::Queued)];
        let refs: Vec<&Ticket> = tickets.iter().collect();
        let now = 100 * DAY;
        let mut found = objective(&goal, &refs, &[], now);
        found.forecast = Some(now + 10 * DAY);
        found.autopilot = Autopilot::Manual;
        let on_time = aimed(found.clone(), Some(now + 9 * DAY), true);
        assert_eq!(on_time.health, Health::OnTrack, "within the slack");
        assert!(levers(&on_time, true).is_empty());
        let late = aimed(found, Some(now + 5 * DAY), true);
        assert_eq!(late.health, Health::AtRisk);
        assert_eq!(levers(&late, false).len(), 1, "no pilot, no pilot's lever");
        let found = levers(&late, true);
        assert_eq!(found[0].1, Remedy::Autopilot);
        assert_eq!(found[1].1, Remedy::Target(now + 10 * DAY));
        assert_eq!(late.lever.as_deref(), Some("Autopilot day and night"));
    }
}
