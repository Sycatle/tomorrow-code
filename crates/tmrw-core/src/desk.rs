//! Where the questions of a session wait for their answers.
//!
//! The session of the conversation owns one [`Desk`]. Its calls, and those of its subagents, ask
//! through it: the question leaves as an `Event::PermissionRequest` and the call resumes when
//! `Command::Permission` brings the answer back.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::BoxFuture;
use tmrw_tools::{Answer, Approver, CALLER, Question};
use tokio::sync::{mpsc, oneshot};

use crate::parking::Parking;
use crate::{Event, SessionId};

/// A question that waits for its answer.
struct Waiter {
    question: Question,
    reply: oneshot::Sender<Answer>,
}

#[derive(Clone)]
pub(crate) struct Desk {
    shared: Arc<Shared>,
    /// Where the questions go when nobody attends the session.
    parking: Option<Parking>,
}

struct Shared {
    session: SessionId,
    events: mpsc::Sender<Event>,
    /// The questions waiting, with what each can take for an answer.
    pending: Mutex<HashMap<String, Waiter>>,
    next: AtomicU64,
}

impl Desk {
    pub(crate) fn new(session: SessionId, events: mpsc::Sender<Event>) -> Self {
        Self {
            shared: Arc::new(Shared {
                session,
                events,
                pending: Mutex::default(),
                next: AtomicU64::new(1),
            }),
            parking: None,
        }
    }

    /// The questions of a session nobody attends go to the inbox.
    pub(crate) fn unattended(mut self, parking: Parking) -> Self {
        self.parking = Some(parking);
        self
    }

    /// Gives `answer` to the call that waits for `id`. Nothing happens when none does. An
    /// answer the question does not take (a mode to work in, for a call) is a refusal: no client
    /// changes what the question does not offer.
    pub(crate) fn answer(&self, id: &str, answer: Answer) {
        let waiting = self.shared.pending().remove(id);
        if let Some(Waiter { question, reply }) = waiting {
            let answer = match question.accepts(&answer) {
                true => answer,
                false => refused(),
            };
            // The call was cancelled meanwhile: nobody needs the answer.
            let _ = reply.send(answer);
        }
    }
}

impl Shared {
    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<String, Waiter>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Forgets a question when its call is dropped, answered or not. One that goes unanswered (its
/// call settled it otherwise, or went away) is withdrawn from the hosts that show it.
struct Waiting {
    shared: Arc<Shared>,
    id: String,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.shared.pending().remove(&self.id).is_some() {
            let _ = self.shared.events.try_send(Event::PermissionWithdrawn {
                session_id: self.shared.session.clone(),
                id: self.id.clone(),
            });
        }
    }
}

fn refused() -> Answer {
    Answer::Deny { instruction: None }
}

impl Approver for Desk {
    fn park(&self, question: Question) -> Option<BoxFuture<'static, Result<String, String>>> {
        let parking = self.parking.clone()?;
        Some(Box::pin(async move { parking.park(question).await }))
    }

    fn ask(&self, question: Question) -> BoxFuture<'static, Answer> {
        let shared = self.shared.clone();
        let (call, agent) = CALLER
            .try_with(|caller| {
                let agent = (caller.depth > 0).then(|| caller.session.to_string());
                (
                    Some(caller.call.to_string()).filter(|call| !call.is_empty()),
                    agent,
                )
            })
            .unwrap_or_default();
        Box::pin(async move {
            let id = format!("perm-{}", shared.next.fetch_add(1, Ordering::Relaxed));
            let (answer, reply) = oneshot::channel();
            let waiter = Waiter {
                question: question.clone(),
                reply: answer,
            };
            shared.pending().insert(id.clone(), waiter);
            let _waiting = Waiting {
                shared: shared.clone(),
                id: id.clone(),
            };
            let request = Event::PermissionRequest {
                session_id: shared.session.clone(),
                id,
                question,
                call,
                agent,
            };
            if shared.events.send(request).await.is_err() {
                return refused();
            }
            reply.await.unwrap_or_else(|_| refused())
        })
    }
}

#[cfg(test)]
mod tests {
    use tmrw_tools::{ApprovedMode, Topic};

    use super::*;

    async fn answered(topic: Topic, answer: Answer) -> Answer {
        let (events, mut sent) = mpsc::channel(4);
        let desk = Desk::new(SessionId("s".into()), events);
        let question = Question {
            tool: "t".into(),
            agent: None,
            topic,
        };
        let asked = tokio::spawn(desk.ask(question));
        let Some(Event::PermissionRequest { id, .. }) = sent.recv().await else {
            panic!("a question is sent");
        };
        desk.answer(&id, answer);
        asked.await.unwrap()
    }

    #[tokio::test]
    async fn an_answer_the_question_does_not_take_is_a_refusal() {
        let mode = Answer::AllowIn {
            mode: ApprovedMode::AcceptEdits,
        };
        let call = Topic::Call {
            summary: "ls".into(),
            reason: "r".into(),
            rule: None,
            caution: None,
        };
        assert_eq!(answered(call.clone(), mode.clone()).await, refused());
        assert_eq!(answered(Topic::EnterPlan, mode.clone()).await, refused());
        assert_eq!(answered(call, Answer::Allow).await, Answer::Allow);
        let plan = Topic::ExitPlan {
            plan: None,
            file: None,
        };
        assert_eq!(answered(plan, mode.clone()).await, mode);
    }

    #[tokio::test]
    async fn a_call_that_asks_is_named_with_its_question() {
        let (events, mut sent) = mpsc::channel(4);
        let desk = Desk::new(SessionId("s".into()), events);
        let question = Question {
            tool: "Edit".into(),
            agent: None,
            topic: Topic::Call {
                summary: "a.rs".into(),
                reason: "r".into(),
                rule: None,
                caution: None,
            },
        };
        let caller = tmrw_tools::Caller {
            session: "s".into(),
            model: "m".into(),
            depth: 0,
            call: "toolu_1".into(),
            prompt_id: None,
            effort: None,
            agent_type: None,
        };
        let subagent = tmrw_tools::Caller {
            session: "agent-7".into(),
            depth: 1,
            ..caller.clone()
        };
        let asking = desk.clone();
        let call_question = question.clone();
        let asked =
            tokio::spawn(CALLER.scope(caller, async move { asking.ask(call_question).await }));
        let Some(Event::PermissionRequest {
            id, call, agent, ..
        }) = sent.recv().await
        else {
            panic!("a question is sent");
        };
        assert_eq!(call.as_deref(), Some("toolu_1"));
        assert_eq!(agent, None, "the session itself asks");
        desk.answer(&id, Answer::Allow);
        asked.await.unwrap();

        let asking = desk.clone();
        let call_question = question.clone();
        let asked =
            tokio::spawn(CALLER.scope(subagent, async move { asking.ask(call_question).await }));
        let Some(Event::PermissionRequest { id, agent, .. }) = sent.recv().await else {
            panic!("a question is sent");
        };
        assert_eq!(agent.as_deref(), Some("agent-7"));
        desk.answer(&id, Answer::Allow);
        asked.await.unwrap();

        let asked = tokio::spawn(desk.ask(question));
        let Some(Event::PermissionRequest { id, call, .. }) = sent.recv().await else {
            panic!("a question is sent");
        };
        assert_eq!(call, None, "outside a call");
        desk.answer(&id, Answer::Allow);
        asked.await.unwrap();
    }

    #[tokio::test]
    async fn replies_answer_an_inquiry_and_nothing_else() {
        let option = |label: &str| tmrw_tools::InquiryOption {
            label: label.into(),
            description: "-".into(),
            preview: None,
        };
        let inquiry = Topic::Inquiry(
            tmrw_tools::Inquiry::new(vec![tmrw_tools::InquiryQuestion {
                question: "Which?".into(),
                header: "H".into(),
                options: vec![option("a"), option("b")],
                multi_select: false,
            }])
            .unwrap(),
        );
        let replied = Answer::Replied {
            replies: [("Which?".to_owned(), tmrw_tools::Reply::Wrote("c".into()))].into(),
            notes: [("Which?".to_owned(), "only on Linux".to_owned())].into(),
        };
        assert_eq!(answered(inquiry.clone(), replied.clone()).await, replied);
        assert_eq!(answered(inquiry.clone(), Answer::Allow).await, refused());
        let mode = Answer::AllowIn {
            mode: ApprovedMode::Default,
        };
        assert_eq!(answered(inquiry, mode).await, refused());
        let call = Topic::Call {
            summary: "ls".into(),
            reason: "r".into(),
            rule: None,
            caution: None,
        };
        let plan = Topic::ExitPlan {
            plan: None,
            file: None,
        };
        for other in [call, Topic::EnterPlan, plan] {
            assert_eq!(answered(other, replied.clone()).await, refused());
        }
    }
}
