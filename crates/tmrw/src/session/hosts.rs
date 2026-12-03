//! The hosts a sandboxed command reaches that no list names: put to the person at the screen,
//! once per host and session, as Claude Code's "Network request outside of sandbox".

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use tmrw_tools::{Answer, Approver, Question, Topic};

/// What the person is asked about a host: the title of Claude Code's dialog.
const TITLE: &str = "Network request outside of sandbox";

/// What the person said about a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostAnswer {
    Allowed,
    Refused,
    /// Nobody is there to ask.
    Unasked,
}

/// Who answers for the hosts of a session, and what was answered. Nobody is there until a
/// sandboxed command of a person's session has run.
#[derive(Default)]
pub struct HostQuestions {
    /// The approver of the last command that may reach the network.
    approver: Mutex<Option<Arc<dyn Approver>>>,
    /// The answer for each host. Held across a question, so that the connections a command opens
    /// at once wait for one answer instead of asking again; a connection to another host waits
    /// too, as the person answers one question at a time.
    answered: tokio::sync::Mutex<HashMap<String, bool>>,
}

impl std::fmt::Debug for HostQuestions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostQuestions").finish_non_exhaustive()
    }
}

impl HostQuestions {
    /// From now on, `approver` answers for the hosts: the commands that run are the caller's.
    pub fn listen(&self, approver: Arc<dyn Approver>) {
        *self.approver.lock().unwrap_or_else(PoisonError::into_inner) = Some(approver);
    }

    /// Whether the person lets a command reach `host:port`, which `reason` says no list allows:
    /// asked once per host, the answer kept for the session.
    pub async fn allows(&self, host: &str, port: u16, reason: &str) -> HostAnswer {
        let mut answered = self.answered.lock().await;
        if let Some(allowed) = answered.get(host) {
            return HostAnswer::of(*allowed);
        }
        let approver = self
            .approver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(approver) = approver else {
            return HostAnswer::Unasked;
        };
        let question = Question {
            tool: TITLE.to_owned(),
            agent: None,
            topic: Topic::Call {
                summary: format!("Host: {host}:{port}"),
                reason: format!("{reason}. Do you want to allow this connection?"),
                rule: Some(format!("WebFetch(domain:{host})")),
                caution: None,
            },
        };
        let allowed = matches!(approver.ask(question).await, Answer::Allow);
        answered.insert(host.to_owned(), allowed);
        HostAnswer::of(allowed)
    }
}

impl HostAnswer {
    fn of(allowed: bool) -> Self {
        match allowed {
            true => Self::Allowed,
            false => Self::Refused,
        }
    }
}

#[cfg(test)]
mod tests {
    use futures::future::BoxFuture;

    use super::*;

    struct Person {
        answer: Answer,
        asked: Mutex<Vec<Question>>,
    }

    impl Approver for Person {
        fn ask(&self, question: Question) -> BoxFuture<'static, Answer> {
            self.asked.lock().unwrap().push(question);
            let answer = self.answer.clone();
            Box::pin(async move { answer })
        }
    }

    fn person(answer: Answer) -> Arc<Person> {
        Arc::new(Person {
            answer,
            asked: Mutex::default(),
        })
    }

    #[tokio::test]
    async fn a_host_is_asked_once_and_the_answer_kept() {
        let hosts = HostQuestions::default();
        assert_eq!(
            hosts.allows("docs.rs", 443, "not listed").await,
            HostAnswer::Unasked
        );

        let yes = person(Answer::Allow);
        hosts.listen(yes.clone());
        assert_eq!(
            hosts.allows("docs.rs", 443, "not listed").await,
            HostAnswer::Allowed
        );
        assert_eq!(
            hosts.allows("docs.rs", 80, "not listed").await,
            HostAnswer::Allowed
        );
        let asked = yes.asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].tool, TITLE);
        assert_eq!(
            asked[0].topic,
            Topic::Call {
                summary: "Host: docs.rs:443".into(),
                reason: "not listed. Do you want to allow this connection?".into(),
                rule: Some("WebFetch(domain:docs.rs)".into()),
                caution: None,
            }
        );
    }

    #[tokio::test]
    async fn a_host_the_person_refuses_stays_refused() {
        let hosts = HostQuestions::default();
        let no = person(Answer::Deny { instruction: None });
        hosts.listen(no.clone());
        assert_eq!(hosts.allows("evil.io", 443, "x").await, HostAnswer::Refused);
        assert_eq!(hosts.allows("evil.io", 443, "x").await, HostAnswer::Refused);
        assert_eq!(no.asked.lock().unwrap().len(), 1);
    }
}
