//! The suggested starts of the New page (`GET /api/starters?p=`): the sessions to take up again,
//! read from the state of the page. A click fills the input with the text.

use tmrw_web_types::{Session, SessionState, Starter, StarterKind, Timestamp};

/// The most starts the page offers.
const SHOWN: usize = 6;
/// How far back a failure is still worth taking up, in seconds.
const RECENT: Timestamp = 3 * 24 * 3600;

/// The paused sessions, then those that failed lately, the newest first, of `project` when given.
pub fn starters(sessions: &[Session], project: Option<&str>, now: Timestamp) -> Vec<Starter> {
    let mut picked: Vec<&Session> = sessions
        .iter()
        .filter(|session| project.is_none_or(|id| session.project == id))
        .filter(|session| match session.state {
            SessionState::Paused => true,
            SessionState::Failed => session
                .ended_at
                .unwrap_or(session.started_at)
                .ge(&(now - RECENT)),
            _ => false,
        })
        .collect();
    picked.sort_by_key(|session| {
        (
            session.state != SessionState::Paused,
            std::cmp::Reverse(session.ended_at.unwrap_or(session.started_at)),
        )
    });
    picked
        .into_iter()
        .take(SHOWN)
        .map(|session| {
            let paused = session.state == SessionState::Paused;
            Starter {
                kind: if paused {
                    StarterKind::Paused
                } else {
                    StarterKind::Failed
                },
                project: session.project.clone(),
                tag: if paused {
                    "Resume · paused".to_owned()
                } else {
                    "Recent failure".to_owned()
                },
                title: session.title.clone(),
                sub: session.status.clone(),
                text: if paused {
                    format!("Resume \"{}\" where it stopped", session.title)
                } else {
                    format!(
                        "Resume \"{}\", which failed: {}",
                        session.title, session.status
                    )
                },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, project: &str, state: SessionState, ended: Option<Timestamp>) -> Session {
        Session {
            id: id.to_owned(),
            title: format!("titre {id}"),
            project: project.to_owned(),
            branch: "main".to_owned(),
            state,
            status: "statut".to_owned(),
            account: String::new(),
            started_at: 0,
            ended_at: ended,
            objective: None,
            ticket: None,
            segments: Vec::new(),
            host: None,
            progress: None,
        }
    }

    #[test]
    fn paused_sessions_come_first_then_recent_failures_of_the_project() {
        let now = 10 * 24 * 3600;
        let sessions = [
            session("old", "a", SessionState::Failed, Some(1)),
            session("fail", "a", SessionState::Failed, Some(now - 60)),
            session("pause", "a", SessionState::Paused, None),
            session("done", "a", SessionState::Done, Some(now)),
            session("other", "b", SessionState::Paused, None),
        ];
        let shown = starters(&sessions, Some("a"), now);
        let titles: Vec<&str> = shown.iter().map(|starter| starter.title.as_str()).collect();
        assert_eq!(titles, ["titre pause", "titre fail"]);
        assert_eq!(shown[1].kind, StarterKind::Failed);
        assert_eq!(starters(&sessions, None, now).len(), 3);
    }
}
