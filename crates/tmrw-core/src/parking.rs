//! What a session nobody attends does with a question: it parks it in the inbox and goes on. The
//! answer, a person's or the recommendation's once the delay runs out, comes back as a message
//! of the session, the way the report of a background task does.

use tmrw_tools::{Answer, Inquiry, Question, Topic, decision_text};
use tokio::sync::mpsc;

use crate::inbox::{Inbox, InboxEntry, InboxKind, Parked, SettledBy, now_ms};
use crate::{Command, Event, SessionId};

/// The inbox of a session without a client, with what it needs to give an answer back.
#[derive(Clone)]
pub(crate) struct Parking {
    inbox: Inbox,
    project: String,
    session: SessionId,
    events: mpsc::Sender<Event>,
    /// Weak: the session ends when its host drops the commands, not when a decision waits.
    commands: mpsc::WeakSender<Command>,
}

impl Parking {
    pub(crate) fn new(
        inbox: Inbox,
        project: String,
        session: SessionId,
        events: mpsc::Sender<Event>,
        commands: mpsc::WeakSender<Command>,
    ) -> Self {
        Self {
            inbox,
            project,
            session,
            events,
            commands,
        }
    }

    /// Parks the questions and returns the id of the decision. Only an inquiry parks: a call to
    /// approve waits for a person.
    pub(crate) async fn park(&self, question: Question) -> Result<String, String> {
        let Topic::Inquiry(inquiry) = &question.topic else {
            return Err("Nobody can approve this now: it is refused".into());
        };
        let recommendation = inquiry
            .recommended()
            .map(|replies| {
                serde_json::to_value(Answer::Replied {
                    replies,
                    notes: Default::default(),
                })
            })
            .transpose()
            .map_err(|why| why.to_string())?;
        let entry = self
            .inbox
            .park(Parked {
                session: self.session.clone(),
                project: self.project.clone(),
                kind: InboxKind::Question,
                question: serde_json::to_value(inquiry).map_err(|why| why.to_string())?,
                recommendation,
                reversible: true,
            })
            .await?;
        let parked = Event::DecisionParked {
            session_id: self.session.clone(),
            decision: entry.clone(),
        };
        let id = entry.id.clone();
        // A host that is gone parks all the same: the entry is durable.
        let _ = self.events.send(parked).await;
        self.expire_later(entry);
        Ok(id)
    }

    /// Takes up the decisions this session left waiting before its host restarted: those whose
    /// delay is over apply at once, once.
    pub(crate) fn resume(&self) {
        let parking = self.clone();
        tokio::spawn(async move {
            if let Ok(waiting) = parking.inbox.pending_of(&parking.session).await {
                waiting
                    .into_iter()
                    .for_each(|entry| parking.expire_later(entry));
            }
        });
    }

    /// Applies the recommendation of `entry` when its delay runs out.
    fn expire_later(&self, entry: InboxEntry) {
        let (Some(due), Some(answer)) = (entry.due_at, entry.recommendation.clone()) else {
            return;
        };
        let parking = self.clone();
        tokio::spawn(async move {
            let wait = u64::try_from(due.saturating_sub(now_ms())).unwrap_or(0);
            tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            if let Ok(Some(settled)) = parking
                .inbox
                .settle(&entry.id, answer, SettledBy::Delay)
                .await
            {
                let _ = parking
                    .events
                    .send(Event::DecisionSettled {
                        session_id: parking.session.clone(),
                        decision: settled.clone(),
                    })
                    .await;
                parking.deliver(settled);
            }
        });
    }

    /// Gives the answer of a settled decision of this session back to it as a message.
    pub(crate) fn deliver(&self, settled: InboxEntry) {
        if settled.session != self.session || settled.kind != InboxKind::Question {
            return;
        }
        let parking = self.clone();
        tokio::spawn(async move {
            let (Ok(inquiry), Some(Ok(answer))) = (
                serde_json::from_value::<Inquiry>(settled.question.clone()),
                settled.answer.clone().map(serde_json::from_value::<Answer>),
            ) else {
                return;
            };
            let by_delay = settled.settled_by == Some(SettledBy::Delay);
            let text = format!(
                "<system-notification>Decision {}: {}</system-notification>",
                settled.id,
                decision_text(&inquiry, &answer, by_delay)
            );
            let Some(commands) = parking.commands.upgrade() else {
                return;
            };
            let queued = Command::Enqueue {
                text,
                images: Vec::new(),
                after_turn: false,
                prepared: None,
                now: false,
            };
            if commands.send(queued).await.is_ok() {
                let _ = parking.inbox.applied(&settled.id).await;
            }
        });
    }
}
